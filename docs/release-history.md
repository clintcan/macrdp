# Release history

What each release delivered, newest first. (This is the narrative version —
see the [GitHub releases](https://github.com/clintcan/macrdp/releases) for
tags, dates, and downloadable artifacts.)

## v1.0.3 — a security release for fast user switching, plus fixes for opening a MacBook's lid and for macOS 27

A security release: **upgrade if more than one account on your Mac can be logged in at once** (fast user switching).

- **With fast user switching, a client's input no longer reaches the account on the Mac's screen ([GHSA-fqq4-j52r-g448](https://github.com/clintcan/macrdp/security/advisories/GHSA-fqq4-j52r-g448), thanks @jed-smallwood).** If macrdp ran in an account in the background while another account was on the screen, it posted the client's clicks and keys the way a real keyboard's go in, which reaches the account on the screen, and auto-unlock could type the account's password there. Input now goes in that way only while macrdp's own session is the one on the screen, and otherwise only into macrdp's session; auto-unlock types only from the session on the screen.
- **Opening a MacBook's lid no longer breaks capture or shows the session (#409, thanks @antonmos).** Opening the lid could make the virtual display a mirror of the built-in screen, which ScreenCaptureKit can't capture, so connections failed or went black. macrdp now undoes that mirror before capturing and during a session, and puts it back when the last client leaves. With `--shield-primary`, a screen that appears mid-session as a mirror of the session (a lid opened) is separated and covered, in 1.4 s in the contributor's test.
- **The microphone and smart cards work on macOS 27 (#479, #456, thanks @eduardocp for the diagnosis).** On macOS 27 `/dev/console` stays owned by root while a user is logged in, so the microphone driver refused every feed (apps recorded silence) and the smart-card driver couldn't find macrdp. Both now ask macOS who is at the screen. On macOS 27, update the microphone driver when the controller offers it (Settings › Media), and click **Install Smart-Card Handler…** once more if you use smart cards.
- **Keys carry the flags a Mac keyboard gives them (#480).** Arrows arrive marked as numeric-pad and Fn keys, and the F-keys and Home, End, Page Up, Page Down, Help and Forward Delete as Fn keys, as from a real Mac keyboard. An app that didn't recognise macrdp's arrow keys may now (#437).

**Verified before release**

- Live on a Mac mini with the release candidate and Windows 11 mstsc: clicking, typing, dragging and scrolling unchanged, input posted as hardware (its session on the screen), and the keys from #480 (arrows with Shift and Option, Home/End, Page Up/Down, Finder list navigation, an F-key).
- #409 live by the contributor on a MacBook Air (macOS 27.3): a lid opened mid-session, a `kill -9` while shielded, a reconnect around 5 s after leaving.
- #479: inside Core Audio's sandbox on macOS 26, a build that skips `/dev/console` played the user's feed and refused another account's. Not yet tested on macOS 27 itself.
- GHSA-fqq4: unit tests for both rules; fast user switching not tested live here (the reporter's test showed input reaching the served session this way and nothing reaching the screen).
- fmt, clippy (stable and nightly), all 731 tests, the controller's 44 Swift tests, the translation check and the IronRDP pin check.

## v1.0.2 — the virtual display back to its size after a phone, blank recovery for Windows App for macOS, and Screen Recording on Intel Macs

- **The virtual display goes back to its configured size when the last client leaves (#415, thanks @antonmos).** A client far from that size, such as a phone, left the display at its own size after disconnecting, until the next connection changed it again. It now returns to the configured size once nobody is connected, if it was under half or over twice the configured area; a client near the configured size keeps its fast reconnect.
- **Blank recovery is back on for Windows App for macOS (#435, thanks @antonmos).** It had been off for this client since #273, because it advertises the same graphics versions as the iOS app. The check now also looks at the client's platform, so a Mac client whose connection comes up black heals itself again. Windows App on Windows and on iOS stay off.
- **Screen Recording is recognised on Intel Macs (#477, thanks @jed-smallwood).** The permission check read a C `bool` as 4 bytes, so on x86_64 a granted permission could read as missing and clients were disconnected. macrdp's releases are for Apple silicon; this helps anyone who builds it for Intel.
- **With H.264 off, the last change before the screen goes idle is no longer lost, and small changes send less (#391, thanks @wakewon).** Idle notifications could push the final picture (a last keystroke after scrolling, say) out of the capture queue, so it showed only after the next repaint, and a small change on a scaled desktop sent the whole frame. The newest picture is now kept, and updates are worked out by comparing pixels, within ScreenCaptureKit's changed areas where they can be trusted.
- **Settings stays responsive while applying (#443, thanks @wakewon).** Saving now happens in the background, a second Apply waits for the first, edits made during the restart are kept, and Settings says "restarted" only once the new server is listening on its port. Otherwise it says what went wrong: the save failed, the restart failed, or the listener couldn't be confirmed.

**Verified before release**

- Live by the contributors: #415 on a MacBook Air with an iPhone (back to size after disconnects, and a reconnect during the restore); #435 over two days with Windows App for macOS; #477 on an Intel MacBook Air; #391 with Windows App on iOS and with FreeRDP on two macOS versions; #443 with two Applies in a row.
- On a Mac mini, the release candidate with a client connecting over ZeroTier: two Applies from Settings in a row (Sharp text off, then on), each saved, restarted the server and showed "Applied — server restarted" once the new server was listening, about a second after each restart; the client reconnected after each.
- fmt, clippy (stable and nightly), all 718 tests, the controller's 44 Swift tests, the translation check and the IronRDP pin check; CI green on `main` after every merge.

## v1.0.1 — a security release, plus Print Screen and the mouse side buttons

A security release: **upgrade if you use UDP multitransport, auto-unlock or smart-card redirection.** All three are off by default.

- **Unauthenticated UDP peers can no longer degrade a session or fill the peer table ([GHSA-g36r-c8rw-374p](https://github.com/clintcan/macrdp/security/advisories/GHSA-g36r-c8rw-374p)).** Only with UDP multitransport on (`ENABLE_UDP_MULTITRANSPORT` or `ENABLE_LOSSY_AUDIO`). A host that could reach the UDP port, without logging in, could lower a live session's picture quality, keep new clients off UDP, and flood the log; one that could spoof a client's address could also drop its tunnel. Now the bitrate controller counts only a session's own tunnel, and only when its video is on UDP; one address may hold 8 of the 256 peers; a flow starts only with a valid SYN; a peer whose TLS fails is dropped after one warning; and a SYN replaces a live tunnel only once it has been silent for 5 s. Against the same attacks from our internal testing: 3,000 bad datagrams gave one warning (3,000 before), and one host got 8 flows (253 before).
- **Auto-unlock checks the lock before every key ([GHSA-j32f-wvfp-g73x](https://github.com/clintcan/macrdp/security/advisories/GHSA-j32f-wvfp-g73x)).** Only with `--auto-unlock`. It checked once, then typed for about a second, so if someone unlocked the Mac at the keyboard meanwhile, the Backspaces and the password went into the app in front and Return could send them. It now stops as soon as the screen isn't confirmed locked, and two reconnects can no longer run attempts at the same time.
- **A smart-card reset now resets the client's card (same advisory).** Only with smart-card redirection. A reset or power-down from macOS left the card as it was, so a PIN verified on the client's card stayed verified until the session ended. **The smart-card driver needs updating:** the controller offers it (Settings › Media › **Update Smart-Card Handler…**, approved once as administrator). Updating now keeps the USB trigger you chose; before, it went back to the default.
- **Print Screen arrives as F13 (#469, #458),** as with a PC keyboard plugged into a Mac, so a screenshot tool bound to F13 works over RDP.
- **The mouse back and forward buttons work (#461).** They used to be dropped.
- **The controller's buttons, a menu item and window titles are in Title Case (#462, #436),** as Apple's guidelines ask; settings labels stay in sentence case.
- **`macrdp listening` is logged only once the port is bound (#460, thanks @kevinswiber),** so a port already in use no longer prints it just before the error; and the docs no longer say port 3389 needs root (#459, thanks @kevinswiber). Also a release-history wording fix (#472).

**Verified before release**

- Live on a Mac mini with Windows 11 mstsc: auto-unlock after a lock on disconnect; audio over the UDP tunnel through the new listener; the updated smart-card driver loaded and its reader answered (the reset itself is covered by unit tests); Print Screen as F13; the back and forward buttons.
- The UDP attacks from the internal test, run again against the fixed server (numbers above).
- fmt, clippy (stable and nightly), all 703 tests, the controller's 41 Swift tests, the translation check and the IronRDP pin check. The two security fixes were developed privately and checked locally; CI ran for the public PRs, apart from macOS jobs GitHub's runner outage cancelled.

## v1.0.0 — the compatibility promise takes effect

**What 1.0 means.** From this release on, macrdp keeps the promise in [compatibility.md](compatibility.md): the command-line flags, the `config.env` keys, the audit and stats outputs and the install paths keep working across 1.x. A setting that has to go is first deprecated (a warning at startup names its replacement) and removed only in the next major release. Experimental features and hidden flags are not covered. 1.0 is a promise about stability, not a claim that macrdp is finished.

- **Screenshot selections can now be resized over RDP (#433, thanks @antonmos).** macOS's screenshot tool (Cmd+Shift+5) and other apps that drag by the mouse's movement saw every move from the client as no movement, so a selection couldn't be resized. Each move now carries how far the pointer went.
- **A connection whose network is gone is dropped after about 10 seconds when the Mac locks on disconnect (#413, thanks @antonmos; #440).** Before, a client that vanished (sleep, a dropped Wi-Fi) kept its session until TCP gave up, often for many minutes, so the Mac stayed unlocked. This applies with `--lock-on-disconnect` and a blanking mode; elsewhere the old behaviour stays, because dropping early would show the unlocked desktop until the client returns. `TCP_DROP_SECS` sets the time.
- **The controller lets you turn H.264 off while UDP video migration is on (#442, thanks @wakewon).** The switch used to be locked in that case.
- **The controller describes "Report connection quality to the client" as it works since 0.19.5 (#463):** round-trip time from small probes, bandwidth from large pictures.
- **Every command-line flag is now documented, and three `--help` texts are corrected (#444),** as part of checking the compatibility promise against the code.
- CI: harden-runner v2.24.0, which fixes jobs that failed on a DNS lookup (#439), and the controller's video-settings tests now run (#452).

**Verified before release**

- **A 48-hour soak** of the release candidate on a Mac mini (49 h 47 m, with a Windows App or mstsc session connected 96% of the time): one server process throughout, no panics or errors, memory between 22 and 123 MB with no growth, threads and file descriptors steady.
- #433, #413 and #440 live on the Mac mini before the soak.
- fmt, clippy (stable and nightly), all 699 tests, the controller's 41 Swift tests, the translation check and the IronRDP pin check; CI green.

## v0.19.6 — memory that no longer grows with every keystroke and mouse move

- **The server no longer keeps a little memory for every keystroke and mouse move (#431, thanks @jamesjss).** The threads that handle input never emptied macOS's autorelease pool, so each mouse or keyboard event left about 560 bytes behind for as long as the server ran, and reading the cursor through AppKit (a rare fallback) left hundreds of KB a read. A server that had been up for 28 days had reached 3.2 GB. Input events and the cursor fallback now run inside a pool. Measured with `heap` on a Mac mini: a one-minute session on v0.19.5 left 2,428 `CFData` objects behind (from 29); a session over twice as long with this fix left 72.

**Verified before release**

- fmt, clippy (stable and nightly), all 690 tests (a new one checks that cursor reads free their memory, and fails without the fix), the controller's 39 Swift tests, the translation check and the IronRDP pin check; CI green.
- On a Mac mini with Windows App for Mac: the `heap` measurements above, before and after the fix. The fix has run there for a short while so far (one session, no errors); the change itself is small.

## v0.19.5 — the microphone from mstsc on Windows 11 at the right speed, and faster connects

- **The microphone from mstsc on Windows 11 no longer plays fast and choppy (#427, #432; thanks @eduardocp for the report and the measurements).** mstsc 10.0.26100 sends only half the audio it should when it records in mono: 441 bytes every 10 ms at 44.1 kHz, so the voice came out high-pitched with gaps. Asking for a different packet size or for 48 kHz didn't help; in stereo the same mstsc sends the full stream. The server now offers stereo first and takes it whenever the client offers it, keeping mono for clients that can't do stereo. The mic stream uses about twice the bandwidth (about 1.4 Mbit/s), the same as the sound going the other way.
- **Faster connects on a Mac that has been up a long time (#426, thanks @jourdant).** On macOS 26.6.2, WindowServer can leave thousands of invisible windows behind over display sleep and wake, and each of macrdp's display queries then took about 8 seconds: a client sat on a black screen for up to 17 s after logging in. macrdp now asks only for the displays and the windows on screen, which takes about 20 ms.
- **The first picture comes sooner (clintcan/IronRDP#13, thanks @rophy).** The server no longer sends a network test burst before the session starts; it measures the link from the first large picture instead. On a 3 Mbit/s link with 100 ms latency the first picture came about 1.8 s sooner, and clients still see the network as fast on a LAN.
- **A redirected camera logs its progress once a minute (#428)**, not once a second. The manual now explains why a webcam redirected as a RemoteFX USB device shows grey on mstsc, and to use mstsc's *Video capture devices* option instead.
- **A test that could fail at random is fixed (#430).**

**Verified before release**

- fmt, clippy (stable and nightly), all 689 tests, the controller's 39 Swift tests, the translation check and the IronRDP pin check; CI green for every PR.
- On a Mac mini in daily use, with Windows 11 mstsc 26100 and Windows App for Mac: the microphone opened in stereo at the full 44,100 frames a second and sounded right on both. The release code then ran for 34 hours on one server process with no panics or errors.

## v0.19.4 — a security release, and a file paste that survives a new copy on the client

A security release: **upgrade if other people have accounts on your Mac.**

- **Two ways for another account on the same Mac to reach what isn't theirs ([GHSA-w8w5-9q5x-4v5p](https://github.com/clintcan/macrdp/security/advisories/GHSA-w8w5-9q5x-4v5p), thanks @devtrf).** Both need a second account on the Mac (an ordinary, non-admin one); neither is reachable over the network.
  - **The redirected drive** (only with drive redirection on; it's off by default). The drive's local file server answered during the 4 s before macrdp mounted it, and the path it asked for wasn't secret, so another account could mount the client's drive first and read or write it until macrdp's own mount failed and cut it off. The server now starts only when macrdp mounts, and mounting needs a random token that no reply reveals. What remains is a window of milliseconds in which an account would have to race macrdp's own mount, and it would be cut off as soon as macrdp's mount failed.
  - **The stored password.** The controller (and `dist/install.sh`) stored your Mac login password with a command that carried it in its arguments, and every account on the Mac can read other users' process arguments while they run. It now goes to the Keychain through the command's input instead, and the controller checks it was stored. If other people have accounts on your Mac and you set or changed the password in the controller before 0.19.4, consider changing your Mac login password.
- **A copy on the client no longer aborts a file paste in progress (#422).** Copying anything on the client while a file was being pasted onto the Mac made the paste fail. The paste now keeps reading from the file list it started with. Verified with a 408 MB file: the paste finished 40 s after a new copy on the client, byte-exact.
- **Sharp text has a switch (#421).** Settings › Media › **Sharp text** turns the lossless text refinement on or off (the `LOSSLESS_TEXT` setting; on by default). Before, only `config.env` could change it.
- **Docs (#423):** the paste gate for 1.0 recorded as verified.

**Verified before release**

- fmt, clippy (stable and nightly), all 686 tests, the controller's 39 Swift tests and the translation check; CI green for every PR.
- **A 48 h soak** of this code (main plus the security fix) on a Mac mini in daily use: one server process throughout, 0 panics, memory 17–120 MB tracking sessions with no growth, flat threads and open files, 5 connections, 24 resizes, no mstsc pipeline restart.
- Live on the same Mac with Windows 11 mstsc: a redirected drive mounted through the new token path and a file opened on it; the controller stored the password, and the server started by launchd read it with no Keychain prompt; the paste test above.

## v0.19.3 — config.env read the same way everywhere, and a likely fix for mstsc drops after moving between monitors

A fix release.

- **A likely fix for mstsc dropping the session after its window moves between monitors (#419).** About 40 s after the move, mstsc failed to decode a graphics message (`GfxEventDecodingW2S1PduFailed`, 0x80070057), restarted its graphics pipeline, and a later move ended the session ("protocol error", 0xd06). The cause found: the lossless text refinement (v0.14.0) restarted its ClearCodec sequence number at 0 on every display reset, and every resize sends one, while the protocol counts it for the whole session; so the first refinement after a resize, sent once the screen went still, carried a number mstsc didn't expect. FreeRDP accepts any number after a reset, which hid it. The count now runs for the session and moves on only when a refinement is actually sent. On a Mac mini, 13 resizes, four with long pauses afterwards, passed cleanly; before, about 1 in 9 resizes was followed by a drop, so more use will confirm it. If you turned lossless text off for this (`LOSSLESS_TEXT=0`), you can turn it back on.
- **One way to read config.env, in the server and the controller (#410, #412, #414, #416, #417).** Several ways the file could be silently misread, or stop the server from starting:
  - A flag given both by a setting and in Extra flags (`--bind`, `--width` with a virtual display, `--enable-aac`, `--bitrate=10`) **stopped the server from starting**, and launchd restarted it in a loop. The last value now wins (`BITRATE` and `CURSOR_SCALE` still win over Extra flags).
  - On/off settings were on only for `1`, so `ENABLE_H264=true` turned H.264 off. Now `1`/`true`/`yes`/`on` and `0`/`false`/`no`/`off` work, in any case, for every setting and for the switches passed on as environment variables (`BLANK_RECOVERY=off` used to leave blank recovery on).
  - A comment after a value (`KEY=1  # note`) became part of the value; a byte-order mark at the start of the file hid the first setting; a lone `\r` line ending merged two lines. All are read now.
  - Startup warns about a setting macrdp doesn't read (a typo, a removed key, or one from a newer release) and about a value it doesn't understand, instead of ignoring them silently. The audit-log settings (`MACRDP_AUDIT_JSON`, `MACRDP_AUDIT_LOG_MAX_BYTES`, `MACRDP_AUDIT_LOG_MAX_FILES`) in config.env now take effect; before they had none there.
  - The controller showed settings off that the server had on, after a line with Windows line endings (seen on a Mac mini: Adaptive bitrate and Lossy UDP audio), and it now reads values exactly as the server does: on/off spellings, the primary-screen mode, any non-loopback listen address as "network", `--bitrate=N` in Extra flags. A setting listed twice is changed where the server reads it, so a toggle no longer snaps back.
  - With a password file (`PASSWORD_FILE`) the controller reported a wrong Keychain password and its "Re-enter Password…" saved into the Keychain the server wasn't reading. It now follows the server's password source and `USERNAME`. A password file saved with extra or Windows line endings, or a byte-order mark, also works now.
- **The adaptive bitrate restarts after a live resize (#411)**, at the configured rate as on a new connection, instead of carrying a congestion estimate made for the old picture size (seen as low as 0.5 Mbit/s on a LAN). It was first thought to cause the mstsc drops above; it doesn't (#418).
- **Docs:** a draft compatibility promise for 1.0 (#408), the upstream IronRDP watch list (#407), and the 0xd06 history (#418).

**Changed behaviour** (per the compatibility draft): an on/off value other than `0`/`1` now means what it says, or the default with a startup warning, instead of off; an empty value (`KEY=`) means the default instead of off; a flag repeated in `EXTRA_FLAGS` or on the command line takes the last value instead of failing.

**Verified before release**

- fmt, clippy (stable and nightly), all 683 tests, the controller's 34 Swift tests and the translation check; CI green for every PR. Each config and sequence fix is mutation-checked (its test fails with the fix reverted).
- #419 live on a Mac mini with Windows 11 mstsc (lossless text on, a 1920×1080 and a 1366×768 monitor): 13 resizes, four of them followed by 1-8 minutes still, with no decode failure or drop. #410's startup warnings seen live on the same Mac (a leftover `FORK_WORKERS`), and the controller's line-ending bug reproduced from its `config.env`. The controller fixes are covered by unit tests; the new controller hasn't been run on the mini yet.

## v0.19.2 — login-token parsing, a cursor-size picker, and hotkeys off the server thread

A fix release.

- **Hardened parsing of the client's login token (#395, thanks @ceozero).** `picky-asn1-der` 0.5.9 decodes the NTLM/SPNEGO token a client sends during sign-in, before it is authenticated. 0.5.8 fixes a decoding bug that made sign-in fail with "Read NTLM signature is invalid" for a client whose SPNEGO reply leaves out an optional field; 0.5.9 keeps reads inside their enclosing structure, enforces its size limit when skipping values, and wipes its buffers.
- **Cursor size from the controller (#398, thanks @ceozero).** Settings › Advanced has a **Cursor pointer scale** picker, saved as the new `CURSOR_SCALE` config key (the `--cursor-scale` flag): enlarge the forwarded pointer when a client upscales the desktop but draws the pointer at 1:1. A `--cursor-scale` left in Extra flags is ignored when the key is set, so the two can't clash and stop the server from starting.
- **Window cycling and Spotlight can't stall the server (#405).** Cmd+` (window cycling) and Cmd+Space (Spotlight), and their Option variants, make Accessibility calls into other apps. They ran on the thread that serves every session, so a slow app held everything up; they now run on their own thread, in order, with the keys typed right after them still landing in the new window or Spotlight. A press stuck behind a slow app for over a second is dropped rather than taking focus late.
- **Docs (#404):** the audio silence rebuild (v0.17.1) seen working live.

**Verified before release**

- fmt, clippy (stable and nightly) and all 666 tests, the controller's 25 Swift tests and the translation check; CI green for every PR.
- #405 ran on a Mac mini for hours in normal use with no dropped presses, errors or watchdog warnings, and its worker is unit-tested (order, panics, a full queue, stale presses). **Correction (2026-12-18):** the live Option+` / Option+Space check reported here didn't exercise it: the trial's `config.env` had inline comments after `ALT_BACKTICK_SWITCH=1` and `ALT_SPACE_SPOTLIGHT=1`, which this version still read as part of the value, so both hotkeys were off (fixed in 0.19.3). #395's test pins the exact post-fix error. #398 checked by its author; the picker hasn't been tried live by us.

## v0.19.1 — a stuck server restarts itself, and a relay security fix

A fix release.

- **A stuck server now restarts itself (#401).** The RDP server runs on macrdp's main thread, and the health watchdog only checked the worker threads, so a call on the main thread that never returned froze every session and every new connection while the watchdog stayed silent (a Mac mini froze for two hours on 2026-12-16; the likely cause, not proven). A heartbeat beside the server now lets the watchdog see that: the process restarts within about a minute and first saves a stack sample to `~/Library/Logs/macrdp-stall-<time>.txt`. Accessibility calls now wait at most 1 s for an app (macOS's default is 6 s), and the display helpers at most 15 s.
- **Security: the relay socket no longer exempts loopback from the login guard (#400).** With `--relay-socket` on and macrdp listening only on loopback, a relayed connection that named 127.0.0.1 as its client (as HAProxy does for connections from a local tunnel) skipped the rate limit and the lockout, leaving only the relay-wide cap of 20 refused logons an hour. Loopback is now exempt only when the relay socket is off. Relayed connections rejected before they were served also no longer fill the relay's tracking table, which could close the relay to everyone until a restart.
- **Less wasted work for audio (#399).** The audio capture stream also captured full-size video that macrdp threw away (about 39 frames a second for the whole session); it now asks for a tiny picture once a second.
- **Docs (#402):** the architecture notes describe the server's main-thread model; the Japanese lock warning states its condition like the other languages.

**Verified before release**

- fmt, clippy (stable and nightly) and all 661 tests; CI green on Linux and macOS for every PR.
- #400 live A/B through a test relay: v0.19.0 accepted 7 of 7 wrong passwords from a relayed 127.0.0.1, v0.19.1 locked out after 5. #399 live on a MacBook and the mini: about 1 dropped frame a second instead of ~39, sound fine.
- #401 ran for over 10 hours on the mini that froze (Alt+Tab with the switcher, Ctrl+Option+G, reconnects) with no false restart. Not verified: the watchdog firing on a truly stuck thread.

## v0.19.0 — the controller in Chinese and Japanese, and a faster app switcher

A feature release.

- **The controller in Simplified Chinese, Traditional Chinese and Japanese (#377, thanks @wakewon; #392).** A language menu in the controller and Settings follows macOS by default and switches live, without losing unsaved settings. Each language is one folder of strings, so adding another needs no code; anything not yet translated shows in English, and CI checks every table. The server's notifications and permission prompts are localized too. The Chinese lock warning uses Apple's own names for the Lock Screen setting.
- **A faster app switcher (#385, #386, thanks @antonmos).** With the switcher HUD on, a Tab press only moves the highlight and the app switches once, on release, as native Cmd+Tab does; the process list is no longer rescanned mid-hold. Bringing an app forward now runs off the input path with a 250 ms limit per call, so a busy or hung app can no longer stall the keyboard and mouse.
- **Click or hover the switcher's icons (#387, thanks @antonmos).** Hovering an icon in the HUD selects it, clicking switches to that app.
- **Settings captions wrap (#390).** Long explanations in Settings › Display and Advanced were cut off after one line; they now show in full under their switch.
- **Docs (#389):** the manual says plainly that the screen-hiding modes cover the screen only while someone is connected, and points to Lock while away.
- **CI (#393):** the Linux build jobs now block outbound network traffic outside an allowlist instead of only logging it.

**Verified before release**

- fmt, clippy (stable and nightly) and all 656 tests run locally on macOS, plus the controller's 25 Swift tests and the translation check; CI green on Linux for every PR. GitHub's macOS runners were scarce on 14–15 December, so some macOS CI jobs were cancelled while queued; for #385 and #392 the affected checks passed on an earlier commit or were run locally.
- #385–#387 live-checked by their author (Windows App for macOS, `--shield-primary`, HUD on). #377 is covered by its unit tests and the translation check; not yet tried live in every language.

## v0.18.0 — guided permission setup, a sharp picture on phones, and a session-only microphone

A feature release.

- **Guided permission setup (#376, thanks @wakewon).** The controller now walks you through Screen Recording and Accessibility in a Setup Guide, shows whether each is granted, and opens the right System Settings pane. When you grant one while the server runs, the server restarts by itself once nothing is connected (only when it runs as the LaunchAgent). In mirror mode macrdp now starts listening before Screen Recording is granted: a client can sign in and is then refused with "insufficient privileges" until macrdp.app has access, and a startup warning says so. If capture is refused with an ambiguous error, macrdp checks both grants in a fresh process and allows one verified retry instead of blocking until restart; audio stays off during that one attempt.
- **A sharp picture on iPhone and other small clients without H.264 (#373, thanks @antonmos).** Clients that decline H.264 get BGRA capture (no colour-format round trip) and, on a small client, the virtual display runs 1:1 at the session size instead of being scaled from a HiDPI mode.
- **Show "macrdp Microphone" only during a session (#380, #374 microphone half).** An opt-in switch under Settings › Media › Microphone: the device is then listed only while a client redirects its microphone (or an app still records from it), so it doesn't clutter device pickers when nobody is connected. It applies at once; update the microphone driver (Settings › Media) to get it.
- **Light and dark app icons (#375, thanks @wakewon).** The app icons follow macOS's icon style; with the default style the Dock and Finder show a new light icon, and the familiar navy one with the dark style.
- **Clipboard stall warnings (#381, thanks @antonmos, and #384).** When an RDP client stops answering clipboard requests (seen with Windows App for macOS), macrdp now says so in the log instead of failing silently. Log-only; clipboard behaviour is unchanged.
- **Alt+Tab or Cmd+Tab to Finder with no window open brings Finder forward (#382, thanks @antonmos)**, as native Cmd+Tab does, instead of leaving the previous app in front. Window cycling (Cmd+`) no longer stops on Finder's desktop.

**Verified before release**

- fmt, clippy (stable and nightly) and all 646 tests run locally on macOS, plus the controller's 20 Swift tests; CI green on Linux and macOS for every PR.
- #376 live on a MacBook: Setup Guide state, a normal connection, Screen Recording revoked (sign-in, then refused) and re-granted (exactly one automatic restart per grant, only while idle), and a connection afterwards.
- #380 live on a MacBook: the device hides and reappears with a session, stays while an app records, survives a Core Audio restart, and another account can't change the setting.
- #373 and #382 confirmed live by their author; #375's icons built and checked with Xcode 27.

## v0.17.1 — sound on every connection, and video that recovers after congestion

A fix release for the two known issues listed in the last releases.

- **No sound on some connections (#368).** When a connection resizes the virtual display, the system-audio capture stream could go on delivering only silence (all-zero samples) for the whole session, while the Mac was in fact playing sound; macrdp drops silent audio, so the client heard nothing. It struck on some resizes, not all, which is why it looked like "the first connection after a restart". macrdp now asks Core Audio whether something is playing, and if the capture has delivered only zeros for 1.5 s while it is, it rebuilds the capture stream (with a backoff, at most 5 times until sound arrives). Each connection also logs when its first audible audio arrived (`audio: first audible samples … after_ms=`).
- **Video stayed blocky for a long time after congestion (#371).** With `--adaptive-bitrate`, the climb back after a congestion episode slows down near the bitrate where the trouble began, so it doesn't run straight back into it. That slow zone had no upper end, so after an episode that began at a low bitrate the whole climb to the ceiling crawled: a 33-hour LAN session spent 69% of its time near the 0.5 Mbit/s floor, with a median of 45 minutes to climb back. The slow zone is now limited to 80–125% of the trouble point.
- **Dependency update: `p521` 0.14.1 (with `ecdsa` 0.17.1 and `elliptic-curve` 0.14.3) for RUSTSEC-2026-0662.** The advisory covers P-521 ECDSA signing of a prehash of 66 bytes or more, which can leak the private key. macrdp gets `p521` only through `picky` (IronRDP's NLA/CredSSP) and signs nothing with P-521 keys, so it isn't expected to be affected; updated anyway.
- **Docs:** the TODO list is current again, and the docs name the server's new provisioning profile.
- Signed with the new Developer ID certificate (valid to January 2028); nothing changes for users.

**Verified before release**

- fmt, clippy (stable and nightly) and all tests, run locally on macOS; CI green on Linux and in the macOS integration test. For #371, GitHub had no macOS runner free for the macOS unit tests (cancelled after waiting), so those ran locally only.
- Audio: the stale stream captured live on a Mac mini with mstsc (all-zero samples for minutes while Firefox played); with the fix, four restart-and-connect rounds all had sound within half a second. The rebuild itself hasn't been seen firing live yet, since the stale stream didn't recur in those rounds.
- Bitrate: unit tests and a replay of the logged session's pattern; not yet watched live.

**Known issues**

- On a LAN, the adaptive bitrate can still cut when mstsc is slow to decode (the delay rises without any packet loss); it now recovers within seconds instead of minutes.

## v0.17.0 — a local relay socket

A feature release. A tunnel or reverse proxy running on the Mac can now hand connections to macrdp together with each client's real address, so the login lockout and the audit log count the actual client instead of the Mac itself.

- **Local relay socket (`--relay-socket`, config `RELAY_SOCKET=1`, off by default) (#364).** A private socket, `~/Library/Application Support/macrdp/relay.sock` (mode 0600, only your account can connect), through which a relay on the same Mac forwards connections. Each must start with a PROXY protocol v2 header naming the client; macrdp then treats that address as the connection's, for the login lockout, the rate limit and the audit log. TLS and NLA still run end to end with the client. The header is trusted only on this socket: the TCP listener never reads one, so nobody on the network can claim an address. With the option off, macrdp listens exactly as before.
- **A cap on refused sign-ins through the relay (#366).** The lockout counts per address, and through the relay the address is what the relay says, so a relay passing on dishonest addresses could spread password guesses over invented ones. Refused relayed sign-ins are therefore also counted across all addresses: after 20 within an hour (`RELAY_MAX_FAILURES`, `RELAY_FAILURE_WINDOW_SECS`; 0 turns it off), new relayed connections are closed until the oldest refusal is an hour old. Direct connections and open sessions are unaffected; honest relayed clients wait too while it holds.
- **A switch in the controller (#365):** Settings → Advanced → "Accept connections from a local relay", with a paragraph in the user manual, and a new page, [docs/relay-socket.md](relay-socket.md), on setting a relay up, with a tested HAProxy configuration. The statistics endpoint's caption is corrected too (it still described a loopback port; it has been a private socket since v0.16.0).
- **IronRDP updated** to a fork commit that makes its TCP connection source public, so with the relay socket on, TCP connections are still accepted by IronRDP's own code, with the same behaviour as before.

**Verified before release**

- fmt, clippy (stable and nightly) and all tests; CI green on Linux and macOS.
- On a Mac mini with a build of this code: a session relayed through the socket was attributed to the client's real address in the audit log (and a direct connection on the TCP port was unchanged, UDP audio included); with the cap lowered to 2, two wrong-password sign-ins through a relay closed the cap, the third relayed connection never reached the server, and a direct connection was still accepted.

**Known issues**

- The first connection after macrdp starts sometimes gets its sound late, choppy or not at all, because the UDP audio path takes long to come up (or doesn't); later connections are fine. Seen back to v0.12; being investigated.
- After a burst of congestion the adaptive bitrate can stay low for a while, so video looks blocky; on an all-wired setup, turning adaptive bitrate off and setting a fixed bitrate avoids it.

## v0.16.1 — one display identity, and two Mac clean-ups

A small release. It stops macrdp from adding a new display to macOS on every start, and documents two problems that made sessions on a Mac mini choppy.

- **One virtual display identity across starts (#361).** Each start used to register a display macOS had never seen (its serial was the process id), and macOS keeps a colour profile, a stored mode and an arrangement for every display it has seen: a Mac mini had 164 macrdp profiles, a MacBook 247. macrdp now reuses one identity per user account, falling back to a per-process one only when another macrdp of the same user already holds it. To clear the profiles that piled up: `sudo rm /Library/ColorSync/Profiles/Displays/macrdp-*.icc`.
- **A monitor switched off but left plugged in can make sessions choppy over days (#362).** macOS kept retrying the monitor's copy protection (HDCP), which started a ColorSync loop that slowly loaded the Mac. Keep the monitor on, or unplug it; the [gotcha](macos-gotchas.md) says how to spot and clear it.
- **Two mstsc quirks documented (#360).** A protocol error 0xd06 when Windows switches the display mstsc runs on (most likely; not reproduced on demand), and no resizing after mstsc was closed while windowed (set the Display slider back to Full Screen).
- **Dependency update: `serde_json` 1.0.157 (#359)** for RUSTSEC-2026-0649 and RUSTSEC-2026-0650. macrdp parses no JSON itself (serde_json comes in through IronRDP's client-side code, `picky` and log output), so no release was exposed.

**Verified before release**

- fmt, clippy (stable and nightly) and all tests; CI green on Linux and macOS.
- On a Mac mini with a build of this code: the first start added one display profile, three restarts added none, and ColorSync's display registry stayed the same size; connecting with mstsc, reconnecting and resizing worked.
- On a MacBook with real virtual displays: the stable identity is reused, a second display while it is held falls back to the process id, and the stable one is free again afterwards.

**Known issues**

- The first connection after macrdp starts sometimes gets its sound late, choppy or not at all, because the UDP audio path takes long to come up (or doesn't); later connections are fine. Seen back to v0.12; being investigated.
- After a burst of congestion the adaptive bitrate can stay low for a while, so video looks blocky; on an all-wired setup, turning adaptive bitrate off and setting a fixed bitrate avoids it.

## v0.16.0 — security release

A security release. It fixes the issues in two advisories, [GHSA-hj29-c88f-pgxc](https://github.com/clintcan/macrdp/security/advisories/GHSA-hj29-c88f-pgxc) (network) and [GHSA-cq74-q9j5-33c7](https://github.com/clintcan/macrdp/security/advisories/GHSA-cq74-q9j5-33c7) (other accounts on the same Mac), found in an internal security review. Please upgrade, especially if you turned on UDP multitransport or your Mac has more than one user account. **Smart-card users: reinstall the smart-card handler after upgrading** (the menu-bar controller offers it).

- **UDP multitransport (off by default).** A peer now counts as connected only once it acknowledges the server's random sequence number, so a forged source address gets nothing back but one small reply, and the server's buffering is bounded. Before, a sender could make macrdp flood a third party, or grow its memory without limit.
- **Login lockout.** The lockout now counts refused logons, including attempts made while another session is live, and only a successful logon resets it; how a connection ends no longer touches it. IPv6 is counted per /64. An address may have at most 3 connections waiting for a login verdict at once (`GUARD_MAX_PENDING`). **Loopback is exempt only when macrdp is bound to loopback** (`GUARD_EXEMPT_LOOPBACK` overrides). A client that drops in the middle of the login exchange counts as one refusal, which the next successful logon clears.
- **Local channels closed to other accounts.** A redirected drive's NFS server now serves only macrdp's own mount (a random per-mount key in every file handle, a secret export path, one mount answer). The smart-card bridge and the stats endpoint are Unix sockets in your Library folder with a check of the connecting user; the app-switcher HUD and the screen shield talk over a private socket pair with no port. The "macrdp Microphone" device accepts audio only from the logged-in user. Ports 40242–40245 are gone, with `MACRDP_SCARD_PORT`, `MACRDP_HUD_PORT`, `MACRDP_SHIELD_PORT`, `MACRDP_STATS_PORT` and `STATS_PORT`.
- **Input from a connected client is bounded.** Drive labels can't name a parent or hidden folder, and two drives with the same name get separate mountpoints; a pasted file larger than the free disk space is refused; channel messages are capped (256 MiB static, 64 MiB dynamic); directory listings stop at 100,000 entries.
- **Helpers and settings.** Release builds use only the helpers inside the app (the `MACRDP_*_HELPER` overrides work in debug builds only), and system tools run from `/usr/bin`. The controller keeps every `config.env` value on its own line and checks an app's bundle ID before adding it.
- **Pasted files are marked as downloaded,** as AirDrop and browsers do, so Gatekeeper checks a pasted app or script before it runs. Documents open as usual.
- **Smart-card handler and microphone driver updates.** The controller detects an outdated smart-card handler (it can't reach the new bridge) and offers the update at launch and in Settings, and offers the updated microphone driver as before.
- **IronRDP updated** to fork commits with the UDP listener changes, the client's address reported with the login result, and the bounded drive listing.
- **Docs:** the security model is stated plainly (any process running as your own user can read the login password macrdp keeps in the Keychain), and the roadmap has a "Road to 1.0" section.

**Verified before release**

- fmt, clippy (stable and nightly) and all tests; each security fix has a test that fails when the fix is removed.
- Attack checks against the fixed code: UDP amplification from 57–220× down to one 20-byte reply, and memory flat (6.6 → 6.8 MB) under a 200,000-datagram flood, spoofed and handshake-completing, in and out of order.
- Live with Windows 11 mstsc on a MacBook: UDP multitransport (reliable and lossy tunnels, H.264 over UDP, AAC); the lockout with wrong passwords against v0.15.0 as a control, including takeover attempts while a session was live; a redirected drive's read/write/rename/delete and mount attacks refused (with and without the export path); a 574 MB file pasted both ways byte-exact; the screen shield and the app switcher; the smart-card bridge read a TPM virtual smart card as the user and as root and refused another account; the microphone refused another account's feed.
- On the Mac mini (2026-12-06/07, about 19 h of daily use with Windows 11 mstsc over the LAN, UDP on with AAC on the lossy tunnel, multi-monitor, YouTube): no errors from the changes. Frame delivery measured the same as v0.15.0 with the same video pinned (47.8 vs 44.8 fps sent). The issues it surfaced also occur on earlier releases and are listed below.

**Known issues**

- mstsc can end the session with a protocol error (0xd06) most likely when Windows switches the display mstsc runs on, for example when you return to a Windows PC you had been using remotely from another computer: mstsc's graphics decoder fails (Event Viewer: `GfxEventDecodingW2S1PduFailed`, 0x80070057). Reconnect. A client limitation, also seen on v0.11.2 (see known-quirks.md).
- After a burst of congestion (a resize, say) the adaptive bitrate can stay low for a while, so video looks blocky; on an all-wired setup, turning adaptive bitrate off and setting a fixed bitrate avoids it.
- Sound can crackle for the first minute of an mstsc session, before audio moves to the UDP tunnel.
- Copying anything on the client while a large file is being pasted onto the Mac aborts the paste; copying files over 2 GB through the clipboard fails at 2 GB (a Windows limit; use drive redirection).
- With fast user switching, if a different user is at the Mac's console, smart cards and the redirected microphone don't work.
- mstsc with **Smart sizing** on can squeeze a multi-monitor session into one monitor's width; turn Smart sizing off (see the manual).
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.

## v0.15.0 — H.264 by default

New installs and command-line users now get H.264 video, which needs far less bandwidth than bitmaps once the screen moves and enables lossless text, adaptive bitrate and blank recovery. Keys released in another window no longer stay down, and macrdp now builds on current upstream IronRDP.

- **H.264 is on by default, thanks @rophy (#353).** `--no-h264` (config `ENABLE_H264=0`) serves bitmaps only; `--enable-h264` is still accepted and does nothing. **Existing controller installs keep bitmaps:** their config has `ENABLE_H264=0` written in it, so nothing changes silently. To switch, turn on *H.264 video* in the controller's Settings → Video. Clients without H.264 (Windows App for Android) still get bitmaps automatically.
- **A key released in another window no longer stays down, thanks @rophy (#351).** mstsc and FreeRDP send no key-up for a key released while their window has no focus; when they get the focus back, macrdp now releases the keys it still thought were held.
- **FreeRDP mouse wheel, thanks @rophy (#346).** Wheel values from FreeRDP's advanced-input channel are scaled and oriented like the normal input path.
- **IronRDP updated (#350).** macrdp now builds on upstream IronRDP `fc998f1c`. Seven of macrdp's changes to IronRDP are now upstream, leaving 15 (see `docs/ironrdp-divergences.md`).
- **Docs:** Blank is the recommended screen mode over Detach (it connects faster and lets the Mac lock); a security policy and a contributing guide.

**Verified before release**

- CI green on Linux and macOS (fmt, clippy, all tests, `cargo deny`, the IronRDP pin guard).
- On the Mac mini with #350 (2026-12-04/05): Windows 11 mstsc with AAC over the lossy UDP tunnel, a live resize, a USB Xbox controller, the camera, and the clipboard (text, formatted text, files); Windows App for Android (graphics pipeline declined, bitmap updates, rotation); a client takeover.
- Drive redirection: an automated read/write/rename/delete run with FreeRDP (byte-exact 5 MB read and 3 MB write), and mounted on the mini.
- Microphone end to end from FreeRDP on a MacBook to the mini's virtual microphone (Voice Memos recorded and played back). FreeRDP's macOS client needs `/microphone:sys:mac,channel:2` up to FreeRDP 3.34.1 (fixed upstream after it).
- #351 and #353: rophy's live tests (Windows 10 mstsc, FreeRDP), plus fmt, clippy and the tests here; not yet run on the mini.
- **No 48-hour soak for this release.**

**Known issues**

- mstsc with **Smart sizing** on can squeeze a multi-monitor session into one monitor's width; turn Smart sizing off (see the manual).
- Multi-monitor: the Detach and Blank modes and Windows App for macOS are untested with several monitors.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.

## v0.14.0 — Sharp text over H.264, sound sooner, steadier blank recovery

Text and UI stay sharp over H.264: once the screen is quiet, macrdp re-sends the changed text tiles losslessly. Sound reaches the client about 25 ms sooner, and blank recovery no longer disturbs a healthy Windows 10 mstsc session. All four changes are by @rophy.

- **Lossless text, on by default, thanks @rophy (#341).** H.264 blurs small text and thin lines. When the screen goes quiet, macrdp now sends the tiles that changed again with ClearCodec, which is lossless, so text, icons and UI edges come out exact. It works on single-monitor sessions; it's off for multi-monitor, `--capture-nv12` and H.264 over the lossy UDP tunnel, and `--no-lossless-text` (`LOSSLESS_TEXT=0`) turns it off. Every H.264 frame now also tells the client which tiles changed.
- **Sound about 25 ms sooner, thanks @rophy (#344).** The resampler now processes each ScreenCaptureKit audio buffer as soon as it arrives instead of waiting for part of the next one, and its own delay dropped from 11.7 ms to 3.3 ms. Measured on FreeRDP: 23–27 ms less from a sound starting to the client receiving it.
- **Blank recovery leaves a healthy Windows 10 mstsc alone, thanks @rophy (#342).** Windows 10 mstsc mixes zero and nonzero render times in its reports while it shows the desktop, which blank recovery read as a black screen: 10 of 40 fresh connects were needlessly re-handshaked and one was dropped. For mstsc-class clients (graphics capabilities up to V10.6) the detector now counts nonzero reports instead of needing three in a row; Windows App for macOS keeps the stricter rule, so a real blank on it is still recovered.
- **Blank recovery no longer loses an armed attempt, thanks @rophy (#343).** A recovery armed while the capture was throttled (the keyframe drain, the frame-rate floor) was counted but never ran, so the last attempt could be lost and a black session stayed black.
- **Dependency update: `pin-project-lite` 0.2.19.** 0.2.17 was yanked from crates.io; nothing in macrdp was affected.

**Verified before release**

- CI green on Linux and macOS (fmt, clippy, all tests, `cargo deny`, the IronRDP pin guard).
- Lossless text: live on the Mac mini with Windows App for macOS at 2× (Retina).
- Blank recovery: 40 Windows 10 mstsc connects with no false recovery (rophy); the recovered attempts, 10 of 10 on mstsc (rophy).
- Audio: rophy's FreeRDP measurements; Windows 11 mstsc with AAC over the lossy UDP tunnel on a MacBook (2026-12-03).
- Windows App for Android connected and stayed connected (graphics pipeline declined, bitmap updates) on 2026-12-03.
- **No 48-hour soak for this release.**

**Known issues**

- mstsc with **Smart sizing** on can squeeze a multi-monitor session into one monitor's width; turn Smart sizing off (see the manual).
- Multi-monitor: the Detach and Blank modes and Windows App for macOS are untested with several monitors.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.

## v0.13.0 — Snappier sessions, a faster first connect, a simpler controller

macrdp now runs as an interactive app instead of a background daemon, so its timers fire on time. The first connect after a restart shows the desktop about 2 s sooner. The controller has a simpler settings window and a user manual. Plus a round of keyboard, audio, clipboard and display fixes.

- **The server ran as a background daemon (#331, #335, #339).** Without a `ProcessType`, launchd started macrdp's LaunchAgent as a daemon, and macOS then ran its timers late. A 33 ms wait woke 70 ms late on an M5 and 113 ms late on an M1, against 4–8 ms now. That covered every timer: the frames that push the last keystroke through mstsc's buffer, the cursor poll, audio and bitrate. A server started from a terminal never showed it. The controller updates an older install's plist itself and keeps its environment variables; launchd uses the new one from the next login, or from the controller's Start or Restart. Found by SferaDev; the fix and the testing are ours.
- **A faster first connect (#337, #338).** The display setup (re-sizing and arranging the virtual displays, starting capture) now runs alongside the connection's handshake instead of before it. On a two-monitor mstsc connect, the video channel is ready at about 1.4 s instead of 7 s, and the desktop appears at about 5 s instead of 7.5 s. `MACRDP_FAST_CONNECT=0` restores the old order. Testing it found and fixed three problems:
  - audio that started during the setup could stay silent for the whole session;
  - mstsc restarting its graphics handshake mid-session left the desktop black (an older bug that fast connect made more likely);
  - the start-up keyframes were read as congestion on a fast link.
- **A simpler controller (#324) and a user manual (#325).** The settings window has five sections, with Start, Stop and Restart in it. [docs/user-manual.md](user-manual.md) covers install, connecting, every setting (with screenshots) and troubleshooting.
- **Keyboard fixes, thanks @rophy (#317, #318, #321, #326, #327).**
  - Held keys are released when a connection ends.
  - Ctrl+key and translated characters no longer leave a key down under a non-US layout.
  - A Windows client's French or British layout types the Windows layout.
  - Num Lock follows the client, and the keypad navigates when it's off.
- **No audio sent while nothing plays, thanks @rophy (#329).** An idle session with sound enabled no longer streams about 180 KB/s of silence.
- **Blank mode keeps the Dock and hot corners, thanks @antonmos (#323, #328).** Hidden panels now go above the virtual display, so a right-side Dock and all four hot corners work, also after a resize.
- **Fixed: zeros in a pasted file (#330).** A client may answer a file-chunk request with fewer bytes than asked; the rest of the chunk was left as zeros. macrdp now asks again for the remainder.
- **Dependency update: `curve25519-dalek` 5.1.0 (RUSTSEC-2026-0620).** The advisory concerns only its AVX-512 backend on x86, which macrdp never enables (it builds for Apple Silicon with default settings), so no release was exposed.
- **Diagnostics (#333, #336).** A keyframe-backoff episode logs what caused it. `MACRDP_VT_REALTIME=0` turns off VideoToolbox's real-time mode, with a benchmark; it stays on by default, since turning it off was faster on an idle Mac but far worse on a busy one.

**Verified before release**

- CI green on Linux and macOS (fmt, clippy, all tests, `cargo deny`, the IronRDP pin guard).
- Live on the Mac mini, which ran each change as it landed: about 15 two-monitor mstsc connects (Windows 11), with YouTube for sound and the timing measurements above; Windows App for macOS at 2× (Retina) and FreeRDP 3.26, with live resizes, from a MacBook Pro; the controller's plist update on a real install; a 267 MB file paste from mstsc (byte-identical).
- **No 48-hour soak for this release.** The mini ran these builds for about a day.

**Known issues**

- The black-desktop fix (recreating the surfaces after mstsc restarts its graphics handshake) is unit-tested but hasn't been seen live since the fix; the trigger didn't recur during testing.
- mstsc with **Smart sizing** on can squeeze a multi-monitor session into one monitor's width; turn Smart sizing off (see the manual).
- Multi-monitor: the Detach and Blank modes and Windows App for macOS are untested with several monitors.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.

## v0.12.0 — Security fixes, a quicker first connect, HiDPI with multi-monitor

Four security fixes found in a review of macrdp's network-facing code, a quicker first connect after a restart, HiDPI in multi-monitor sessions, an option to put the Dock and menu bar on the remote screen, and the camera back in the DMG.

- **Security: a few idle connections could keep everyone out (#307).** With takeovers on (the default), the server negotiated only one newcomer at a time besides the connection being served, so two connections held open without sending anything kept everyone else from connecting, renewably and with no credentials. Up to eight newcomers now negotiate at once. Fix submitted upstream (Devolutions/IronRDP#2535); macrdp carries it as fork divergence (37) meanwhile.
- **Security: the UDP listener reflected small packets as large ones (#308).** With UDP multitransport on (off by default), a 20-byte SYN from any address got a 1232-byte reply, then keepalives for a minute: a 62× reflection. A reply is now no larger than the packet that caused it (real clients pad their SYN to that size, so they see no change), peers that never answer are dropped after 5 s, and the peer table is capped at 256.
- **Fixed: reconnecting often could trip the connection rate limit (#311).** Every connection used one of the 10 attempts per minute an address gets, even after logging in. A connection that authenticates now gives its attempt back, so only failed logins and port scans count.
- **The self-signed certificate names the Mac (#310).** A newly generated certificate carries the Mac's host name and addresses and is valid for 10 years (it was "localhost" until the year 4096), and an expired one is replaced at startup. Existing certificates are left as they are; `docs/cli.md` says how to regenerate one.
- **A quicker first connect after a restart (#303).** The virtual display starts at the size the last session used, so a returning client needs no display change; on a test MacBook the first connect after a restart dropped from 4.5 s to 1.3 s. The blank-screen detector also starts its clock at the first frame, so a slow start is no longer mistaken for a blank screen.
- **HiDPI in multi-monitor sessions (#305).** `--virtual-display-hidpi` now works with `--multi-monitor`: a single-monitor session from a Retina client is sharp at 2×, and a multi-monitor session runs at 1×.
- **New: `--main-display-while-connected` (#304, config `MAIN_DISPLAY_WHILE_CONNECTED`).** In plain virtual-display mode, the session's primary monitor becomes the Mac's main display while a client is connected, so the Dock and menu bar are on the remote screen; when the last client leaves, the Mac's own screen is main again and windows come back to it. A setting in the controller.
- **Fixed: the camera in the DMG (#319, #320).** The v0.11.2 DMG's controller was built without the camera extension, so "Enable macrdp Camera" failed with "Missing entitlement". This release's DMG includes it, and the DMG build now refuses a controller without it.
- **Review fixes (#306).** A code review before this release fixed eight smaller issues in the changes above, among them a remembered display size that could stop macrdp from starting.
- Looked into and left as is: a reported NTLM relay (#309) isn't exploitable, since CredSSP binds the TLS key separately; and answering a refused connection with a negotiation failure instead of a reset (#316) would make mstsc show a misleading reason, for every failure code.

**Verified before release**

- Soak: v0.11.2 ran 54 h on the Mac mini (2026-11-25 to 11-27) with every redirection feature on: one process throughout, no panics, no critical log lines; memory peaked at 105 MB in the first hours and was 35 MB at the end, threads and file handles stayed bounded. It also took about 900 hostile connections, malformed handshakes and UDP floods without a restart.
- CI green on Linux and macOS (fmt, clippy, all tests, `cargo deny`, the IronRDP pin guard, and now the fork's UDP listener tests).
- The release build procedure in `packaging/README.md` dry-run end to end: the server with its USB entitlement, the controller with the camera extension, both checked in the DMG.
- Live during development: the security fixes against the measured attacks (two idle connections; a 20-byte UDP SYN) and with real mstsc (UDP audio, takeovers, the new certificate's prompt); the first-connect, HiDPI and main-display changes on a MacBook Pro test server with a MacBook Air (Retina) and a Windows PC with two monitors.

**Known issues**

- Upstream behaviour noted, not changed: Quit doesn't interrupt a connection that is still in its handshake.
- USB: after an auto-reconnect mstsc doesn't re-offer redirected USB devices (connect afresh).
- Multi-monitor: a layout change takes 2–6 s to appear; adding or removing a monitor mid-session, the Detach/Blank modes and Windows App for macOS are untested or unsupported.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.

## v0.11.2 — USB redirection works again

USB redirection has presented no devices since v0.10.10; this release fixes it, and quiets a log warning.

- **Fixed: USB redirection (#300).** From v0.10.10 to v0.11.1 a redirected USB device never appeared on the Mac. The IronRDP rebase in v0.10.10 changed how one handshake message is decoded, and macrdp's USB code stopped answering it (clintcan/IronRDP#8). Also, a device's control channel no longer stalls when its transfer ring wraps.
- **Quieter logs with `RUST_LOG` set, and a warning for a bad one (#292, thanks @rophy).** With `RUST_LOG` set, rustls no longer logs an "Illegal SNI extension" warning on every mstsc or FreeRDP connection; an invalid `RUST_LOG` is reported at startup instead of being silently ignored.

**Verified before release**

- CI green on Linux and macOS; fmt (stable and nightly), clippy, all tests, `cargo deny` and the IronRDP pin guard pass.
- Live on the Mac mini with Windows 11 mstsc: an Xbox controller redirected over RemoteFX USB works on the Mac; microphone, drive, smart-card (a TPM virtual smart card) and camera redirection re-verified on the rebased IronRDP.

**Known issues**

- USB: after an auto-reconnect mstsc doesn't re-offer redirected USB devices (connect afresh); mstsc sometimes resets a device by itself shortly after connecting, and it comes back about 15 s later.
- Multi-monitor: a layout change takes 2–6 s to appear; adding or removing a monitor mid-session, the Detach/Blank modes and Windows App for macOS are untested or unsupported.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.

## v0.11.1 — Multi-monitor follows layout changes, and stops leaking captures

Multi-monitor sessions now follow a client's monitor changes without reconnecting, and a capture leak in v0.11.0's multi-monitor sessions is fixed.

- **Live layout changes in multi-monitor sessions (#298).** When the client's monitors change mid-session (a monitor's resolution, say), the remote monitors follow, 2–6 s after the client reports it. With H.264 the change is applied in place, by restarting the graphics pipeline as MS-RDPEDISP asks, with no reconnect. Windows App on Windows reports a change only after its window is minimized and restored, or after Ctrl+Alt+Break; mstsc reports it at once. Uses a further IronRDP fork change (clintcan/IronRDP#7).
- **Fixed: multi-monitor sessions leaked their screen captures (#298).** Every multi-monitor session in v0.11.0 left its captures running after it ended; enough of them can starve macOS's screen capture. Restarting macrdp, which an upgrade does, ends any leaked ones.
- **Blank-screen recovery now works in multi-monitor sessions (#298),** and a reactivation macrdp triggers no longer counts as a disconnect, so window-follow doesn't sweep the windows away and back (this also helps single-monitor resizes in the Detach/Blank modes).
- **A virtual display gets the mode it asks for** when macOS would keep an earlier one (#298).

**Verified before release**

- CI green on Linux and macOS; fmt (stable and nightly), clippy, all tests, `cargo deny` and the IronRDP pin guard pass.
- Live on the Mac mini with Windows 11 and two monitors: mstsc and Windows App on Windows follow resolution changes on the secondary monitor in place; windows stay put; a macrdp restart reconnects with the current layout, and a blank reconnect heals.

**Known issues**

- Multi-monitor: a layout change takes 2–6 s to appear; adding or removing a monitor mid-session, the Detach/Blank modes and Windows App for macOS are untested or unsupported.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.
- Windows App on Windows: a small audio/video offset at connect, fixed by the resync hotkey.

## v0.11.0 — Multi-monitor sessions, connection quality by default, windows that follow you

A client's monitors can each get their own remote monitor, the client's connection-quality view works by default, and windows move to the remote session and back on their own.

- **Multi-monitor sessions (experimental, #294).** With `--multi-monitor` (`MULTI_MONITOR=1`) and `--virtual-display`, a client using several monitors (mstsc "Use all my monitors", Windows App's multiple displays) gets one virtual display per monitor, arranged like the client's, each with its own capture and H.264 stream. Pointer events go to the monitor they land on, and the bitrate is split by monitor area. Off by default; one-monitor clients are unaffected. Needs two IronRDP fork changes (acceptor (8), server (36)) so the session uses the client's monitor layout.
- **Connection quality reported by default (#293).** macrdp measures round-trip time and bandwidth (a 256 KiB burst while the client logs in, then small probes) and reports them, so mstsc and Windows App no longer warn "Your network might be slow" on a fast network. `NETWORK_AUTODETECT=0` or `--no-network-autodetect` turns it off. **Upgrading:** the v0.10.9 and v0.10.10 install template wrote `NETWORK_AUTODETECT=0`, which keeps it off; remove that line, or use the controller's new toggle.
- **Windows follow you in plain virtual-display mode (#296).** `--restore-windows-on-disconnect` (`RESTORE_WINDOWS_ON_DISCONNECT=1`) now also works without a Detach/Blank mode: on connect the Mac's windows move onto the virtual display the client sees (the primary monitor in a multi-monitor session), on disconnect they move back to the Mac's screen. No more Ctrl+Alt+G on every connect.
- **Controller (#294, #295, #296):** toggles for multi-monitor, connection-quality reporting and moving windows to the remote session.
- **The virtual display survives being re-registered (#231, thanks @SferaDev).** When macOS gave the virtual display a new id (seen after a session ended while the Mac was locked with its displays asleep), every reconnect failed until a restart; macrdp now follows the new id, or recreates the display when it's gone.
- **Connecting to a locked Mac with its displays asleep works (#232, thanks @SferaDev).** A client that authenticates wakes the displays, and capture waits for them.

**Verified before release**

- CI green on Linux and macOS; fmt (stable and nightly), clippy, all tests, `cargo deny` and the IronRDP pin guard pass.
- Live on the Mac mini with Windows 11, two monitors (1920x1080 and 1366x768): multi-monitor on mstsc and Windows App on Windows (each monitor shows its display, clicks and window drags land right, a macrdp restart reconnects by itself, single-monitor sessions after a multi-monitor one are unchanged); windows gathered on connect and returned on disconnect; connection quality "good" on mstsc, Windows App and the legacy bitmap path; connecting to a locked Mac with its displays asleep.

**Known issues**

- Multi-monitor: moving or resizing the client window between layouts isn't followed, blank recovery is off, and it can't be combined with the Detach/Blank modes or a HiDPI virtual display. Windows App for macOS and the legacy bitmap path are untested.
- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.
- Windows App on Windows: a small audio/video offset at connect, fixed by the resync hotkey.

## v0.10.10 — IronRDP rebased onto upstream, two UDP tunnels, clipboard and cursor fixes

macrdp now builds on a current upstream IronRDP, lossy audio and video can both use UDP in one session, and a batch of fixes from contributors.

- **IronRDP rebased onto upstream master 79e763a0 (#275, #276, thanks @rophy).** The fork's changes now sit on upstream code 295 commits newer, and 9 of them are no longer needed. Soaked for 48 hours with no restarts, panics or errors.
- **Lossy audio and video on two UDP tunnels (#288).** With `--enable-lossy-audio` and `--udp-migrate-egfx` both on, mstsc is offered a second, reliable UDP tunnel for video next to the lossy one for audio. Before, video stayed on TCP. Live on Windows 11 mstsc: fast connect, monitor moves, minimize and restore. `MACRDP_UDP_SECOND_TUNNEL=0` turns it off.
- **Mac file paste could be corrupted (#290, found by @zhangyxXyz).** Copying another file on the Mac while Windows was still pasting a large one could feed the rest of the paste the new file's bytes; and a file the client can't receive (a name too long, for example) shifted the numbering so another file was served.
- **The client is told when Screen Recording is missing (#277, thanks @rophy).** If the permission is removed while macrdp runs, the client gets an "insufficient privileges" error instead of a silent failure (mstsc words it as the account not being authorized).
- **Default session-size cap of 4096x2304 (#281, thanks @rophy).** Larger requests showed a black screen on mstsc and FreeRDP; `--max-client-size` still overrides it. Retina sessions (3456x2168) are not affected.
- **Animated cursors (#284, #289, thanks @rophy),** such as Chrome's and Safari's busy cursor, now show, as a still image.
- **Emoji typed from the client arrive as one character (#280, thanks @rophy),** and the last pixel column and row of the H.264 picture are painted (#279, thanks @rophy).
- **Capture fixes (#282, #283, thanks @antonmos):** a resize left over from the previous connection no longer sets the next connection's size, and on the legacy bitmap path, screen areas changed in a dropped frame are repainted.
- **`--version`, and the version in the startup log; a fatal error is now written to `macrdp.log` as well as stderr (#286, #287, thanks @rophy).**
- **Opt-in: `--enable-mac-pointer-moves` (#285, thanks @rophy)** sends the Mac's own pointer moves to the client (off by default).
- **Security:** `url` 2.5.9 for RUSTSEC-2026-0592 (#278).

**Verified before release**

- CI green on Linux and macOS; fmt (stable and nightly), clippy, all tests, `cargo deny` and the IronRDP pin guard pass.
- 48-hour soak of the IronRDP rebase on the Mac mini: no restarts, panics or errors; memory flat.
- Live on the Mac mini with mstsc (Windows 11): picture, sound, resize, minimize/restore, clipboard both ways, drive, stuck-modifier reset, wrong password refused, auto-reconnect; Windows App on Windows connects first time; two UDP tunnels; the paste race (300 MB, byte-exact); cursors.

**Known issues**

- A cursor hidden with macOS's hidden flag (Firefox's full-screen video) still shows on the client.
- Windows App on Windows: a small audio/video offset at connect, fixed by the resync hotkey (also in v0.10.9).

## v0.10.9 — Windows App on Windows connects first time, connection-quality reporting, IronRDP from a fork

The `v0.10.8` tag was never released: its release build stopped in the new IronRDP pin check (below), whose cleanup failed on GitHub's macOS runner after the check itself had passed. v0.10.9 is v0.10.8 plus that fix.

Windows App on Windows no longer disconnects and reconnects three times after connecting, a new opt-in setting reports connection quality to the client, and macrdp now takes its IronRDP changes from a fork instead of copies in this repo.

- **Windows App on Windows connects first time (#273, fixes #269).** It connected and showed the desktop, then was dropped and reconnected three times before it stayed up. Blank-screen recovery mistook it for a black screen: this client reports a render time only for its first frame and zero afterwards, even while it's working. Recovery is now off for clients that advertise its newer graphics capability versions (Windows App on Windows and iOS). mstsc and Windows App for macOS keep it.
- **`--network-autodetect` (#274, from #235, thanks @JulyStar-Lv).** Reports round-trip time and bandwidth to the client, which Windows shows in its connection-quality view. At connect time macrdp sends a 256 KiB burst to measure the real bandwidth: without it, the measurement only saw macrdp's own video rate and mstsc and Windows App warned "Your network might be slow" on a fast LAN. Off by default (`NETWORK_AUTODETECT=1`).
- **IronRDP changes now live on a fork (#271, thanks @rophy).** Every `ironrdp-*` crate comes from clintcan/IronRDP (branch `macrdp`) instead of copies under `vendor/`, one commit per change, so `git log` and `git blame` show each one's history. The move itself changed no source; #274's connect-time measurement was then added on the fork.
- **Supply-chain guard (#272).** `scripts/check-ironrdp-pin.sh` checks that every IronRDP pin is one commit on a protected branch of the fork. It runs in CI, in the daily security scan and before every release build. On the fork, GitHub Actions are off and only the owner can update the `macrdp` branches. Its cleanup is best effort, so a leftover temporary directory can't fail a check that passed.

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, all 389 tests pass, the fork's 40 server tests pass, and `cargo deny` is clean.
- **#273:** live on the Mac mini, Windows App on Windows stayed connected first time, and mstsc and Windows App for macOS kept recovery armed.
- **#274:** with the setting on, mstsc showed 95.42 Mbps and Windows App on Windows 91.27 Mbps, both "good", with no warning and no noticeable login delay. With it off (the release build, normal config), mstsc and Windows App on Windows connected normally.
- **#271:** at its pin, the four crates' source was byte-identical to v0.10.7's `vendor/` copies. Live: mstsc three times, FreeRDP, and a wrong password still refused.

**Known issues**

- Lossy audio and `--udp-migrate-egfx` can't both move to UDP in the same session.

## v0.10.7 — no frozen start on Windows 10 mstsc, an ack-lag cap, UDP out of experimental

Windows 10 mstsc no longer starts some H.264 sessions frozen, a new opt-in setting keeps fast clients from building a video backlog, and UDP multitransport and lossy audio are no longer experimental.

- **Windows 10 mstsc no longer starts H.264 sessions frozen (#230, fixes #229, thanks @rophy).** A legacy bitmap update that reached mstsc just before H.264 started could leave the session frozen on that picture: 7 of 8 fresh connects in rophy's tests. A new connection now holds legacy updates until H.264 is ready, for at most 3 s (`MACRDP_EGFX_LEGACY_HOLD_MS`, 0 = off), and sends the held frame over H.264. A client that declines H.264 gets legacy updates at once.
- **`--h264-max-unacked-frames N` (#262, thanks @antonmos).** Caps how many shipped H.264 frames may await the client's acknowledgement on the TCP path; past it, frames are dropped until the client catches up. On Windows App for macOS at 3456×2168, `H264_MAX_UNACKED_FRAMES=3` cut ship-to-acknowledge latency from 236 to 57 ms (median) and from 2282 to 178 ms (99th percentile). Off by default; try 3–4 for large sessions.
- **UDP multitransport and lossy audio are no longer experimental (#270).** `--enable-udp-multitransport` and `--enable-lossy-audio` are supported, still opt-in. Behind the change: a regression test for lossy audio's channel switch (#268), the path that silently broke in v0.10.0–v0.10.4, and a 48 h soak on mstsc with both on. `--udp-migrate-egfx` stays experimental.
- **Security: `libz-sys` 1.1.33.** It fixes RUSTSEC-2026-0544, a heap overflow in zlib's gzip-file writer (`gz_vacate()`). macrdp reaches zlib only through `flate2` (PNG, and IronRDP's smart-card dependencies), which as far as we can tell doesn't use those gzip-file functions, but the update closes it either way.

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, all 385 tests pass, and `cargo deny` is clean.
- **#230:** Windows 10 mstsc by rophy: 10 of 10 runs showed the picture with default capture and 10 of 10 with `CAPTURE_NV12=1`; with the hold off, 3 of 6 started frozen. On the Mac mini, Windows 11 mstsc, Windows App for macOS and FreeRDP 3.26 all connected with the desktop shown at once (hold under 1 ms to 0.5 s).
- **#262:** mstsc on the Mac mini with `H264_MAX_UNACKED_FRAMES=3` at 3024×1898: no write stalls, the last keystroke shown promptly after fast typing, and a clean reconnect.
- **UDP soak:** 48 h on the Mac mini (v0.10.6, 2026-11-17 to 11-19): no panics or restarts, memory back to its starting 22 MB, and a 27-hour mstsc session with lossy audio on UDP throughout. A ZeroTier connection correctly got no UDP offer.

**Known issues**

- Lossy audio and `--udp-migrate-egfx` can't both move to UDP in the same session.

## v0.10.6 — no restart loop on a wrong password, a HiDPI virtual display, Windows 10 mstsc pictures

A wrong password at setup no longer sends the server into a restart loop, a virtual display can now be a Retina-style 2× display, and Windows 10 mstsc shows a picture. New options are off unless you turn them on.

- **A wrong or missing password no longer starts a restart loop (#267, fixes #266).**
  - **The bug:** the controller saved whatever password you typed. With a typo, the server exited at startup and the login item restarted it about every 10 s, forever. Each restart set up the virtual display and the helpers before checking the password, then failed the check against the Mac account again, which slowed the Mac down and risked locking the account.
  - **The fix:** the controller checks the password (through OpenDirectory) before saving it. The server checks it before any other setup, and under launchd a failure no longer exits: it waits, re-reads the Keychain every 30 s without a login check, and checks again only when the stored password has changed. While it waits, the controller's menu shows "waiting for a valid password" with **Re-enter Password…**. `MACRDP_PARK_ON_AUTH_FAILURE=1/0` overrides; a run from a terminal still exits.
- **HiDPI virtual display (#201, thanks @antonmos).** `--virtual-display-hidpi` (config `VD_HIDPI=1`) makes the virtual display a Retina-style 2× display: the session size is its pixel count and the UI is laid out at half that, so a Retina client gets a sharp desktop instead of tiny UI. `VD_HIDPI=auto` picks the scale per connection from the client's announced scale (Windows App sends 200 with "Optimize for Retina displays" on, 100 with it off), and the pointer is scaled to match. When macOS keeps the display on its half-size variant, the mode is selected the way System Settings does it, in a short-lived helper process. Off by default.
- **Windows 10 mstsc shows a picture (#228, fixes #226, thanks @rophy).** H.264 sessions were black because Windows 10 mstsc needs the `bitstream_restriction` VUI field in the SPS, which VideoToolbox leaves out; the SPS is now rewritten to include it. Bitmap mode was black too: RemoteFX now goes in a Stream Surface Bits command when the client supports it, as upstream IronRDP #2229 does.
- **A frame captured before H.264 is ready no longer delays it on slow links (#265, thanks @antonmos).** The first frame used to go out as up to eight legacy bitmap strips, which took 38–68 s over a WAN while H.264 waited behind them. That frame is now kept and sent again over H.264 once it's ready, and the strips still queued are dropped.
- **Experimental: `--capture-nv12` (#204, thanks @antonmos).** ScreenCaptureKit delivers NV12 straight to VideoToolbox instead of BGRA that macrdp converts on the CPU (measured at 3456×2168: 14.3 → 3.3 ms of CPU per frame). Needs `--enable-h264`; off by default.
- **`--alt-q-quit` (#200, thanks @antonmos).** Option+Q (Alt+Q from Windows) reaches the focused app as Cmd+Q. Off by default; there's a toggle in the controller.
- **The controller welcomes you on first launch (#263).** It has no window or Dock icon, so a first launch now explains where its menu-bar icon is and offers to start the server.

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, and all 380 tests pass.
- **#267:** under the real login item on a Mac mini (with a test account), a missing password left the process running with no restart for over a minute and no display or helper setup; a password that appeared later was picked up within 30 s. The controller's menu and wrong-password dialog were checked on a MacBook.
- **#201:** Windows App (Retina on and off) and Windows 11 mstsc at 1× 1920×1080 on the Mac mini, including the half-size variant case.
- **#228:** Windows 11 mstsc in H.264 and bitmap mode; Windows 10 by the contributor.
- **#265:** mstsc, FreeRDP and Windows App.
- **Not tested live by us:** `--capture-nv12` (experimental, soaked by its author).

**Known issues**

- Windows 10 mstsc can still start an H.264 session frozen (#229); the fix (#230) is waiting on its author.
- Lossy audio and `--udp-migrate-egfx` can't both move to UDP in the same session.

## v0.10.5 — UDP multitransport fixes: the mstsc tunnel stays up, lossy audio plays again

A bug-fix release for UDP multitransport. Nothing changes unless `--enable-udp-multitransport` is on.

- **mstsc's UDP tunnel no longer dies about 90 s into every session (#257).**
  - **The bug:** our UDP transport only sent anything to answer or acknowledge data. With nothing using the tunnel (the default), or a static screen with `--udp-migrate-egfx`, it went silent from our side. mstsc closes a silent tunnel after 65 s, and macrdp then logged `UDP tunnel DEAD` and fell back to TCP.
  - **The fix:** an idle tunnel now gets a keepalive every 10 s (`Config::keepalive_ms`, `DEFAULT_KEEPALIVE_MS` in `vendor/macrdp-rdpeudp`), as MS-RDPEUDP requires ("If there is no data to send, each endpoint MUST periodically acknowledge the last received datagram").
- **Lossy UDP audio (`--enable-lossy-audio`) plays again (#258).** It had been silent since v0.10.0: the tunnel came up and audio streamed into it, but mstsc played nothing. Since the IronRDP update in v0.10.0, mstsc answers the UDP offer with a success message, and macrdp used up the connection's one channel-switch request (Soft-Sync) answering it, so the audio channel was never moved onto the tunnel. `mt_on_response` now leaves the Soft-Sync to the migration gate when lossy audio or EGFX is set to migrate (`mt_has_channel_to_migrate`; vendored divergence (12)).
- **`--udp-migrate-egfx` moves video onto UDP again (#258).** It broke the same way in v0.10.0; video quietly stayed on TCP.
- **Lossy audio no longer drops the first half-second of each connection (#259).** Audio now stays on TCP until mstsc has confirmed the switch to UDP (`lossy_audio_soft_synced` + `DrdynvcServer::soft_sync_response_received`).

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, all 352 tests pass, and the vendored RDPEUDP crate's 57 tests pass. The new keepalive tests were mutation-checked.
- Live on a Mac mini with Windows 11 mstsc on the LAN:
  - **Tunnel:** an 8.6-minute session kept its tunnel the whole time; before the fix, every mstsc session lost it at about 90 s (measured 90.2 s and 90.4 s).
  - **Lossy audio:** silent on v0.10.4 and audible with the fix. mstsc confirms the switch to the lossy tunnel, and sound starts as soon as you connect.
  - **EGFX over UDP:** on v0.10.4 video stayed on TCP; with the fix it moved to UDP and the session ran with no fallback.
  - **ZeroTier:** an mstsc session with lossy audio over ZeroTier ran past the ~60 s point where such sessions used to reset.
- **Not soaked:** the mini has run this code for about an hour.

**Known issues** (none are new in this release)

- Lossy audio and `--udp-migrate-egfx` can't both move to UDP in the same session: a connection gets one channel-switch request, and audio takes it.
- An mstsc window that has reconnected several times decodes video more slowly above ~2 Mbit/s, so `--adaptive-bitrate` can still briefly dip there. Closing and reopening mstsc avoids it.
- Windows 10 mstsc shows a black screen or starts an H.264 session frozen (#226, #229). Fixes are awaiting a rebase (#228, #230).

## v0.10.4 — true-colour cursors, native-style app switching, reverse scroll

Cursor, input and hardening fixes, plus one new option. By default, coloured cursors, the app switcher and the pre-login timeout behave differently; `--reverse-scroll` is off unless you turn it on.

- **Coloured cursors show their true colours, and the pointer hides when an app hides it (#219, thanks @SferaDev).**
  - **Colours:** the wait cursor and other coloured cursors showed red and blue swapped. They are now sent in the byte and row order RDP specifies (`xor_mask_32bpp`: B,G,R,A, bottom row first).
  - **Hiding:** in full-screen video, the pointer now disappears on the client when the video hides it, instead of staying on screen (`fully_transparent` → `DisplayUpdate::HidePointer`). A cursor hidden with `NSCursor.hide()` (rather than replaced by a transparent one) still can't be detected.
  - **Behind it (#255):** our copy of IronRDP never sent a "hide pointer" or "default pointer" update, because an update with no payload produced no bytes. This takes the fix IronRDP made upstream (Devolutions/IronRDP#2274) as vendored divergence (31) in `UpdateFragmenter::encode_next`, to drop at the next pin bump.
- **Alt+Tab and Cmd+\` behave like the native macOS switchers (#197, thanks @antonmos).**
  - A quick Alt+Tab returns to the app you were last in, even after switching by clicking a window or a Dock icon. Apps you only cycled through no longer jump ahead of it (only the landed app is promoted, in `commit_cycle_session`; switches made outside the switcher feed `SWITCHER_FRONT`).
  - Cmd+\` cycles the right app's windows and visits every one, instead of bouncing between the top two.
  - Every plain left click now runs one Accessibility hit-test, on its own `click-focus-hittest` thread, not only under `--map-ctrl-to-cmd`.
- **New option: reverse the mouse-wheel direction (#254, #240).** `--reverse-scroll` (config `REVERSE_SCROLL=1`, or the toggle under Mouse in the menu-bar controller's Input tab) flips the wheel on both axes. It's for a Mac with natural scrolling on, where a tool such as LinearMouse can't see the scroll events macrdp posts. The flip is applied before the wheel accumulator (`wheel_delta`).
- **A client that goes silent before logging in is dropped after 60 s (#256, #186).** Before, a connection that sent its first request and then nothing held the serving connection forever. The 60 s budget leaves room for a client that asks for the password during login. Vendored divergence (32), `SERVE_NEGOTIATION_TIMEOUT`; a timeout returns `TimedOut`, like upstream's `FINALIZE_TIMEOUT`. Upstreamed afterwards as Devolutions/IronRDP#2432 (merged 2026-11-14, `e482e340`), so the divergence drops at the next pin bump.

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, and all 352 tests pass. The new tests were mutation-checked.
- Live on a Mac mini running this exact `main`, with Windows 11 mstsc and Windows App for macOS: connect, reconnect, Option+Tab, and a test window of custom coloured cursors (colours, orientation, and hiding).
- Each change was also tested live on its own:
  - **Cursors:** FreeRDP's log shows the hidden pointer arriving; on both FreeRDP and Windows App the pointer disappears in full-screen YouTube.
  - **Switcher:** cycle order, switching by click and by Dock icon, and Cmd+\` window cycling.
  - **Reverse scroll:** both directions.
  - **Pre-login timeout:** a client that sends a Connection Request and then nothing is dropped at 60.1 s. Measured live, mstsc and Windows App close their own connection 8–21 s into a certificate warning and reconnect after the click, so the budget doesn't cut off a person answering one.
- **Not soaked:** the mini has run this exact code for about half an hour.

**Known issues** (none are new in this release)

- An mstsc window that has reconnected several times decodes video more slowly above ~2 Mbit/s, so `--adaptive-bitrate` can still briefly dip there. Closing and reopening mstsc avoids it.
- With mstsc, the UDP tunnel goes quiet about 90 s into a session, and the session continues over TCP.
- Windows 10 mstsc shows a black screen or starts an H.264 session frozen (#226, #229). Fixes are in review (#228, #230).

## v0.10.3 — Finder writes to redirected drives, and the keyframe backoff works

A bug-fix release. By default, only drive redirection behaves differently; the keyframe change also applies to every H.264 session, but keeps the same cadence.

- **Finder can write to a redirected drive (#253).**
  - **The bug:** the drive's files and folders were reported as owned by "system", with read-only access for everyone else. Finder therefore treated the drive as read-only: New Folder silently did nothing, and a rename failed with "another operation is in progress". Commands in Terminal still worked, which is how this went unnoticed.
  - **The fix:** files and folders are now reported as owned by the user macrdp runs as (the server process's uid/gid in the node attributes).
- **Renaming a file or folder on a redirected drive keeps its identity (#253).** A rename used to give the item a new identity on our side, while Finder kept using the old one. The visible effect was an error logged every 5 seconds for as long as the Finder window stayed open; files inside a renamed folder could still be looked for at the folder's old location. A renamed item now keeps its identity, and the paths of everything inside a renamed folder move with it (`FsCache::rename`).
- **`--adaptive-bitrate`'s keyframe backoff now takes effect (#252).**
  - **The bug:** under congestion, the backoff is meant to hold back the periodic keyframe, but VideoToolbox ignores a keyframe-interval change made after encoding starts. So the backoff never did anything.
  - **The fix:** the encoder now schedules the periodic keyframe itself (`keyframe_due`; VideoToolbox gets a never-firing `VT_KEYFRAME_BACKSTOP`).
  - **The cap:** with the backoff working, a session that stays congested would get no healing keyframe at all, so the held-back interval is capped at about 10 s of frames (`stretched_keyframe_interval`; about a minute under the 10 fps floor).

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, and all 339 tests pass. The new tests were mutation-checked, including one on a real VideoToolbox session.
- **Drive redirection:** live on a Mac mini with FreeRDP redirecting a folder.
  - Before the fix, Finder refused New Folder and rename without sending a request.
  - With only the ownership fix, a rename produced the error every 5 s.
  - With both fixes, creating a folder and renaming a file and a folder produced no errors.
- **Keyframes:** live with mstsc on Windows 11.
  - With adaptive bitrate off, 37 keyframes went out, exactly 120 frames apart: the normal 2 s cadence, now from our scheduler.
  - With adaptive bitrate on in a congested session, keyframes came every 600 frames instead of stopping.
- **Not soaked:** the mini has run this exact code for about half an hour.

**Known issues** (none are new in this release)

- An mstsc window that has reconnected several times decodes video more slowly above ~2 Mbit/s, so `--adaptive-bitrate` can still briefly dip there. Closing and reopening mstsc avoids it.
- With mstsc, the UDP tunnel goes quiet about 90 s into a session, and the session continues over TCP.
- Windows 10 mstsc can start an H.264 session frozen (#229). Fixes are in review (#228, #230).

## v0.10.2 — clipboard and drive redirection fixes

A bug-fix release: the session no longer freezes when the Mac's clipboard holds something copied on another Apple device, and restarting macrdp with a redirected drive no longer leaves a stuck mount behind. By default, only clipboard sync and drive redirection behave differently.

- **No more session freezes from Universal Clipboard (Handoff) (#198, @antonmos).** When the Mac's clipboard held an item copied on an iPhone or another Mac, a paste on the RDP client made macrdp read it, and macOS then fetched it from the other device over Bluetooth while the whole session waited. That took 70–662 ms in testing, and 17–21 s on the Mac mini on 11-10. macrdp now neither offers nor reads such items (`is_remote_clipboard`), and macrdp's own clipboard writes stay on the Mac instead of being handed to Handoff. On connect, something copied on the Mac while no client was connected now wins over the client's clipboard; otherwise the client's clipboard is used, as before (`skip_connect_time_fetch`, with `session_end_cc` stamped only by a connection that served a client). A lost fetch reply now holds up later copies for at most 60 s (`STALE_REPLY_GRACE`).
  - Trade-off: an item copied on a third Apple device isn't relayed to the RDP client until something is copied again.
- **A failed connection attempt can no longer break the live session's file paste (#245, @antonmos).** Clipboard state is created for every connection attempt, before authentication. When an attempt failed or lost a preemption, its cleanup could delete the live session's in-progress Windows→Mac paste files. Only a connection that actually served a client cleans up now (its `on_ready` fired).
- **Restarting macrdp with a drive redirected no longer leaves a stuck mount (#251).** A restart could leave the drive's NFS mount pointing at the stopped server. The next start then hung on it until "Disconnect All" was clicked in macOS's "Server connections interrupted" dialog. Now:
  - the mount is made with `deadtimeout=60`, so macOS removes it by itself about a minute after its server disappears, whether from a restart, a crash or a freeze;
  - startup cleanup finds leftover mounts in the kernel's mount table (`getfsstat` with `MNT_NOWAIT`) without touching them, so it can't hang, and each `umount` is bounded at 10 s;
  - a failed unmount is logged at warn with its error.
- Two clarifying comments in `auth_guard.rs` (#242, @SferaDev).

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, and all 333 tests pass. The new tests were mutation-checked: breaking each fix fails its test.
- **Clipboard:** live on a Mac mini with Handoff on, copying on an iPhone and pasting on a Windows 11 PC. v0.10.1 froze the session for 70 ms, and for 662 ms with the phone locked. This release refused the request in about 2 ms with no freeze, and normal copy and paste in both directions still worked.
- **Drive redirection:** live on the Mac mini with FreeRDP redirecting a folder.

  | Case | Result |
  |---|---|
  | Restart with the drive mounted | unmounted in 51 ms |
  | Process killed (SIGKILL) | the next start cleaned up the mount in under a second, with no hang |
  | Process frozen (SIGSTOP) | macOS removed the mount by itself after 80 s, and the session survived |
- **#245** is a bug found by reading the code. It wasn't reproduced with a real client.
- **Not soaked:** the mini has run this code for a few hours.

**Known issues** (none are new in this release)

- An mstsc window that has reconnected several times decodes video more slowly above ~2 Mbit/s, so `--adaptive-bitrate` can still briefly dip there. Closing and reopening mstsc avoids it.
- `--adaptive-bitrate`'s keyframe backoff has no effect: periodic keyframes keep their normal interval under congestion.
- With mstsc, the UDP tunnel goes quiet about 90 s into a session, and the session continues over TCP.

## v0.10.1 — mstsc reconnect and video fixes

A bug-fix release for mstsc users: no more dropped sessions after a successful blank-screen recovery, and no more video stutter with `--adaptive-bitrate` on a LAN. By default, only blank recovery (on by default) and the resync hotkey behave differently; the adaptive-bitrate changes apply only when `--adaptive-bitrate` is on.

- **A session that recovered from a blank screen is no longer dropped (#248).** Right after a reconnect, the server can repaint a blank mstsc window in place. Once it has, a single "nothing presented" report from mstsc used to drop the session anyway, so you saw black, then the desktop, then a reconnect dialog. On a static desktop the menu-bar clock tick could cause that once a minute in a loop. After a recovery, a drop now needs a burst of such reports (3 within 10 s) that also make up at least half of the reports since the recovery, and none once the session has shown 5 seconds of picture. Every logged false drop fails at least one of those tests; every logged real blank passes all three. Tunable with `MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS` and `MACRDP_BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS`, also settable in `config.env`. (In `should_blank_recover`: the one-zero wall-clock fast path is connect-phase only, the heal-confirmation deadline fires only on QoE silence, and the new zero-burst arm is withheld once established and needs a zero majority.)
- **`--adaptive-bitrate` no longer makes mstsc video stutter on a LAN (#249).** It read mstsc's ~120 ms of decode depth during 1080p60 video as network congestion, though the TCP send queue was empty, and swung between 3 and 0.5 Mbit/s and a 10 fps cap every 3–5 s. Delay now counts as congestion only while it keeps growing, or above 400 ms. Cuts are spaced at least 1 s apart so each takes effect, and the climb back slows near the bitrate where trouble began. Tunable with `MACRDP_ADAPTIVE_QUEUE_RISE_MS` and `MACRDP_ADAPTIVE_QUEUE_CEILING_MS`. (`delay_trend`/`delay_pressure`, `hold_trend_decrease`, `increase_step`/`note_decrease`.) In a closed-loop simulation of the controller: the mstsc LAN model averages 2.89 Mbit/s with no floor intervals (0.85 Mbit/s and 48 before); thin 1.0/1.5/2.5 Mbit/s links average 0.99/1.48/2.49 Mbit/s (0.82/1.15/2.03 before) at the same peak delay; a saturated 500 Kbit link backs off exactly as before.
- **The A/V resync hotkey clears queued video first (#249).** Ctrl+Alt+Shift+R now holds new video until mstsc's decoder has caught up, at most 2 s, before the fresh keyframe, which is what minimize→restore did (`resync_drain_step`).
- A clipboard test that could fail on a slow CI runner now runs on a simulated clock (#250).

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, and all 314 tests pass. The new tests replay the logged false-drop and real-blank windows and the measured delay traces, and each part of both fixes is mutation-checked.
- Live with mstsc (Windows 11) on a Mac mini over Ethernet, with YouTube playing, across four rounds. Final round: 7 connections, 3 blank reconnects all healed in place, 0 drops. Adaptive bitrate: 0–12 cuts per connection and no 10 fps periods on a freshly opened mstsc, against 119 cuts and 252 capped frames in one reconnected connection on an earlier build.
- Not soaked: the mini has run this code for about half an hour. v0.10.0's 48-hour soak covered everything else.
- Not tested live: VPN and ZeroTier links with `--adaptive-bitrate`, and Windows App for macOS. Both rest on the replayed logs and models.

**Known issues** (none are new in this release)

- An mstsc window that has reconnected several times decodes video more slowly above ~2 Mbit/s, so `--adaptive-bitrate` can still briefly dip there. Closing and reopening mstsc avoids it.
- `--adaptive-bitrate`'s keyframe backoff has no effect: periodic keyframes keep their normal interval under congestion.
- With mstsc, the UDP tunnel goes quiet about 90 s into a session, and the session continues over TCP.
- Restarting macrdp while a drive is redirected can leave a stale mount until macOS offers "Disconnect All".
- Reading a Universal Clipboard (Handoff) item can stall the session for many seconds; turning off Handoff on the Mac avoids it.

## v0.10.0 — IronRDP update + fixes since v0.9.11

An update to IronRDP plus about four weeks of fixes from contributors. Most of the runtime is unchanged; the behaviour changes are listed below.

**IronRDP update (#194).** macrdp now builds on IronRDP `e258f6a0`, up from `a5d1c682` (391 upstream commits). Several things macrdp used to patch locally are now upstream, so the vendored forks shrank: SuppressOutput, NSCodec, adopting the client's resolution, the keyboard-layout cell, the auto-reconnect cookie, mouse position before button, and auth-gated preemption. macrdp sets them through the builder, including `ConnectionPolicy::Preempt` (upstream's default, `Queue`, would bring back the second-client hang). What it changes for users:

- **A client that stalls while connecting no longer holds the session.** IronRDP now gives the connection's finalize step 30 s (upstream #1890). Before, a wedged client could keep the session slot until another client connected. This replaces #182 (@antonmos).
- **The cursor shows in the iOS Windows App (#211).** 32-bit cursors now carry an AND mask (a backport of upstream #2108, vendored server divergence 29). Reported and confirmed fixed by @JeffSteinbok, who also checked touch mode.
- **FreeRDP and Thincast now get mute-on-minimize.** IronRDP now tells clients the server supports SuppressOutput, so these clients send it, and macrdp mutes the audio and pauses the video while they're minimized, as it already did for mstsc.
- **The auto-reconnect cookie is verified and rotated.** IronRDP now checks a returning cookie and changes it hourly and on every reactivation. A client that reconnects after macrdp restarts carries a cookie that no longer checks out. Upstream refuses that connection, which in testing locked FreeRDP out through repeated retries; macrdp falls back to a normal logon instead, as MS-RDPBCGR 3.3.5.3.11 asks (vendored server divergence 30, reported upstream as Devolutions/IronRDP#2280).

**Fixes and features since v0.9.11**

- `--password-file` reads the password from a file you own with mode 600 or 400 (@rophy, #212).
- `--alt-space-spotlight`: Option+Space opens Spotlight (@SferaDev, #209).
- Input arrives while a write to a slow client is blocked, and Nagle is off on RDP sockets (@SferaDev, #222; vendored server divergence 26).
- After display sleep, the capture reopens instead of freezing on the last frame (@SferaDev, #221).
- Capture no longer holds frames back on displays that refresh no faster than `--fps`, which cuts typing latency (@SferaDev, #220).
- ISO `<>`, JIS, F13–F20 and keypad keys are mapped, so Spanish, German and French clients can type `<` and `>` (@SferaDev, #223).
- Modifier changes reach apps once instead of twice, so VS Code's Shift Shift no longer fires on one press (@SferaDev, #208).
- A fast scroll no longer leaves a backlog that swallows the next reversal (@SferaDev, #210).
- The app switcher closes when stale modifiers are cleared on a reconnect (@SferaDev, #234).
- Auth lockout no longer counts a disconnect after successful authentication, so a client's own auto-reconnects can't lock it out (@SferaDev, #233).
- A second copy on the Mac reaches the client promptly; it was 1–8.5 s late (@SferaDev, #217).
- `--stats-endpoint` counts frames for every client and clears the count on disconnect (@SferaDev, #218).
- On a multi-monitor Mac, mirror mode captures the main display, the one input maps to (#215).
- `--max-client-size` also applies to the size adopted at connect (#216).
- The blank detector's clocks start when the graphics channel is ready, not at TCP accept, so a slow login no longer sets off a needless recovery (#196).
- Keyboard-layout lookups are serialized, so concurrent callers can't abort the process (#227).
- The flush frame keeps a reference to its pixel buffer instead of copying it (@antonmos, #203).
- Dependency security updates: rustls, rustls-webpki, tokio, crypto-bigint and ctutils (#213), libz-sys (RUSTSEC-2026-0418, #243).

**Verified before release**

- CI green on Linux and macOS. `cargo fmt --check` passes on stable and nightly, `cargo clippy --all-targets -- -D warnings` passes, and all 301 tests pass.
- Live with mstsc (Windows 11) on a Mac mini: connect, reconnect, minimize, audio, clipboard (text, rich text and files, both directions), drive redirection, and a server restart while connected, which returns to a normal logon with no lockout. FreeRDP passed live on an earlier build of this branch, and the #211 reporter checked Windows App on iOS on one too.
- A **48-hour soak** on the Mac mini (2026-11-10 01:20Z → 11-12 01:20Z): no restarts and no panics in 2,868 samples, memory 26–121 MB with no upward trend, a steady count of open files, the in-tree abuse harnesses, and one mstsc session that stayed connected for over 12 hours. The raw samples are in `~/macrdp-soak-samples.log` on the mini.

**Known issues** (none are new in this release)

- **Right after connecting, a session that recovered from a blank screen can still be dropped once**, and the client then reconnects on its own. Typically you see black, then the desktop, then a reconnect lasting about 10 s. The blank-recovery wall-clock fast path ignores the recovery's own heal evidence. Seen with mstsc over ZeroTier and on a LAN. Fix planned for v0.10.1.
- **`--adaptive-bitrate` makes video stutter every 3–5 s for mstsc on a fast LAN.** It reads mstsc's acknowledgement pace as congestion and keeps cutting the bitrate. Turning it off removed the stutter in a live A/B. The option is off by default; on a LAN, leave it off (`ADAPTIVE_BITRATE=0`). Separately, its keyframe backoff has no effect: periodic keyframes keep their normal interval under congestion. Fixes planned for v0.10.1.
- With mstsc, the UDP tunnel goes quiet about 90 s into a session, and the session continues over TCP.
- Restarting macrdp while a drive is redirected can leave a stale mount until macOS offers "Disconnect All".
- Reading a Universal Clipboard (Handoff) item can stall the session for many seconds; turning off Handoff on the Mac avoids it. Fix planned for v0.10.1.

## v0.9.11 — input fixes

A bug-fix release for mouse and keyboard input, both contributed by @antonmos. The default runtime path changes only in that clicks, drags and scrolls now carry the modifiers you're holding.

- **Held modifiers reach mouse events (#183).** Clicks, drags and scrolls previously carried no modifiers at all, so a Shift-click selection, a Cmd-click or a Shift-drag didn't work as expected. They now carry the keys actually held, whether or not `--map-ctrl-to-cmd` is on.
- **Ctrl+click → Cmd+click under `--map-ctrl-to-cmd` (#183).** A Windows-style Ctrl+click on a link opens it in a new tab instead of a secondary click. Left button only; it's decided once at button-down and kept for the drag and release, and right/middle clicks and scrolling keep the real modifiers (so Ctrl+scroll is still macOS zoom).
- **No stuck buttons or modifiers after a reconnect (#183).** A connection that dropped mid-click left the button held, so every move on the next connection was a phantom drag until the next click. Each newly served connection now releases held buttons and modifiers once — not on a live resize or blank-recovery reactivation (vendored server divergence 24). Held modifiers are also cleared after 10 s with no input (`MACRDP_MODS_RESYNC_IDLE_MS`, 0 disables), so a key-up lost when the client lost focus can't turn every click into a secondary click. Caveat: a drag interrupted by a disconnect completes as a drop at the last cursor position — see `docs/known-quirks.md`.
- **Ctrl+, → Cmd+, under `--map-ctrl-to-cmd` (#184)**, so Ctrl+, opens an app's Preferences.

## v0.9.10 — microphone redirection

A feature release: **the client's microphone presents as a real macOS input device.** Opt-in and EXPERIMENTAL; the default runtime path is unchanged.

- **New: microphone redirection (#191).** `--enable-microphone-redirection` (config `ENABLE_MICROPHONE_REDIRECTION=1`, or the GUI controller's Settings → Redirection → Microphone) negotiates MS-RDPEAI on the `AUDIO_INPUT` channel and feeds the client's mic into **"macrdp Microphone"**, a Core Audio device in System Settings → Sound → Input, Zoom, Teams, FaceTime and QuickTime. The client opts in too (mstsc: Remote audio → Settings → *Record from this computer*). The driver ships inside `macrdp.app` and is installed once from the controller (one admin prompt, Core Audio restarts; no entitlement).
- **Transport:** received PCM goes through a POSIX shared-memory ring into the plug-in inside `coreaudiod`. The ring is created only once the client negotiates the mic, exclusively, at mode 0644, and wiped and removed when the session ends; the plug-in reads it read-only and validates the header. **Other local accounts on the Mac can read a live stream** — see the loopback-IPC note (channel 5) in `docs/macos-gotchas.md`.
- **Format:** 16-bit PCM at 44.1 kHz only (there is no resampler). A client that can't offer it gets no mic, and macrdp logs why.
- **Upstream:** the protocol layer is vendored `ironrdp-server` divergence (25). Upstream IronRDP now has `ironrdp-rdpeai` (#1645, #1946); macrdp adopts it at the next pin bump.
- **Verified:** live on Windows 11 mstsc with the entitled build — the ring-v2 test recorded the client's voice at −10.6 dB peak; on the final build the log confirms the 44.1 kHz format, a minute of streaming and a clean release on disconnect. Not live-tested on FreeRDP's `/microphone`.
- **Fix (#190):** `--lock-on-disconnect` no longer locks underneath a client that reconnected but is still handshaking (~10 s over ZeroTier). A pending lock holds for a recent authenticated reconnect, or briefly for a just-accepted connection, capped at 30 s so an unauthenticated peer can only delay it.

## v0.9.9 — rich-text clipboard, both directions

A feature release: **formatted text now survives the clipboard in both directions.** On by default; `--no-rich-clipboard` (config `RICH_CLIPBOARD=0`) restores text + images only. **File copy/paste is unchanged.**

- **New: rich text (#189).** The Windows `HTML Format` and `Rich Text Format` clipboard formats map to the Mac's `public.html` and `public.rtf`, so bold, colours, lists and links cross between Word, Outlook or a browser and Mail, Notes, TextEdit or Pages. A Windows copy is fetched as every representation macrdp can use — plain text, one rich format (HTML preferred, RTF otherwise), one image — and published as a **single** pasteboard item, so the app you paste into picks the richest type it understands: a Chrome "Copy Image" (bitmap *plus* HTML) still pastes as an image. A copy offering files always takes the file path. Images embedded *inside* rich text generally don't survive (Word's HTML points at local temp files).
- **Fix: Windows-copied text and images no longer echo back.** They weren't marked as macrdp's own pasteboard writes, so the poller advertised them straight back to Windows, which made the client take over its own clipboard with only what was fetched. Marked now — in a separate marker from the file-paste one, so disconnect cleanup never wipes copied text.
- **Live-verified on Windows 11 (build 26100) mstsc over ZeroTier**, 8/8: Word → TextEdit, Firefox/Chrome → Notes (links clickable), TextEdit → Word, Chrome Copy Image → Preview, files both ways, a Word copy pasted back into Word, plain text into Notepad/Terminal, and `RICH_CLIPBOARD=0`. The live test found and fixed three bugs:
  - **Firefox and Word announce each copy twice**, 5–180 ms apart. Restarting the fetch at once let the first announce's reply be attributed to the second fetch's request — text in the HTML slot and vice versa — so the copy arrived as plain text. The new copy's first request now waits for the superseded reply and discards it (bounded by a 5 s grace).
  - A transient format error on a re-announce: a failed representation is now retried once.
  - **A trailing `^@` pasting Word text into Terminal.** Word can send several trailing NULs and only one was stripped — pre-existing since the first text-clipboard commit. Text now ends at its first NUL.
- **Tip:** if a paste into Word keeps bold but loses colour, that's Word's *Merge Formatting* paste mode, not macrdp — choose *Keep Source Formatting*.

Pre-tag gates: `cargo fmt --check` clean on stable and nightly, `cargo clippy --all-targets -- -D warnings` clean, 239 tests passing.

## v0.9.8 — lock while away: `--lock-on-disconnect` + `--auto-unlock`

A feature release for headless, remote-only Macs, plus a real `--shield-primary` bug fix. **Everything new is opt-in; the default runtime path is unchanged.**

- **New (experimental): `--lock-on-disconnect` (#181, @antonmos).** Locks the Mac about 25 s after the last RDP client leaves (config `LOCK_ON_DISCONNECT=1`). It needs one of the headless modes (`--detach-primary` / `--capture-primary` / `--shield-primary`). The delay is a cancellable safety buffer, so a blank-recovery self-heal reconnect (up to ~12–15 s) doesn't lock under a session that's coming back; tune it with `LOCK_ON_DISCONNECT_DELAY_MS`. It locks by starting the screen saver — the old `CGSession -suspend` trick no longer exists on macOS 26 — which is only a real password-required lock when *Require password after screen saver begins* is **Immediately**; macrdp warns at startup when it isn't.
- **New (experimental): `--auto-unlock` (#181, @antonmos).** When a client connects while the Mac is locked, macrdp types the account password into the lock screen (config `AUTO_UNLOCK=1`) — the same password PAM validated at startup and the connecting client proved via CredSSP. **Off by default** because it acts on the *physical* machine: once it fires, anyone at the Mac has a live desktop, and it undoes a lock it didn't set. Safety properties: a shared per-lock budget of **2** real password submissions (below macOS's 3-free-attempt throttle), reset only on a *confirmed* unlock; it skips rather than guesses when Caps Lock is on, the active layout can't type a character, or the lock state can't be read; and every character is resolved to a keystroke before any is typed. Skipped under `--skip-auth`.
- **Live-verified on a Mac mini** (M1, macOS 26.5): the final pass ran 4/4 lock/unlock cycles over the LAN, lock ~22.5 s after disconnect, unlock ~3 s after connect. The earlier passes — run over ZeroTier from another island, with nobody at the machine — found two bugs — a too-short detection window that raised false "gave up" alarms, and a false give-up leaving the budget spent so the *next* lock couldn't be undone remotely — both fixed and re-verified before merge.
- **GUI (#188).** The menu-bar controller's Display tab gains a **Lock while away** section with both toggles — disabled and cleared unless a Detach/Blank mode is picked, and with a warning when the lock is on without auto-unlock, since a remote-only Mac is unreachable once it locks.
- **Fix: `--shield-primary` now engages on a lid-closed MacBook (#187, @antonmos).** A closed lid removes the built-in panel from the display list entirely, so `ShieldedPrimary::install` failed with *no physical display to shield*. Because the overlay watcher only warns, that silently disabled the shield, `--restore-windows-on-disconnect` **and** the connect-time window gather at once, while the RDP session itself kept working. It now degrades to an empty shield.
- **Known issue:** with `--lock-on-disconnect`, a reconnect started roughly 12–22 s after leaving can be locked mid-handshake — a connection only counts as "back" once it's fully connected. With `--auto-unlock` it self-corrects in about 3 s; with the lock alone, a remote user lands on a lock screen they can't get past. Tracked as a follow-up.
- **Repo hardening (no runtime change):** `.github/CODEOWNERS` with required code-owner review on `main`, fork-PR CI runs gated on approval for all outside collaborators, and SHA pinning of actions enforced.

Pre-tag gates: `cargo fmt --check` clean on stable and nightly, `cargo clippy --all-targets -- -D warnings` clean, 212 tests passing.

## v0.9.7 — dependency & security patch: rustls, cryptoki, h2

A patch over v0.9.6 that carries **three security advisories** out of the dependency tree, plus one user-visible UI change. **No change to the default runtime path** beyond the dependency updates themselves.

- **Security: `rustls` 0.23.40 → 0.23.45 (RUSTSEC-2026-0285).** Rustls accepted TLS 1.3 handshake messages sent at the wrong encryption level — for example a plaintext `EncryptedExtensions` packed into the same record as the `ServerHello` — where RFC 8446 §5.1 requires terminating with an `unexpected_message` alert. The handshake transcript is still authenticated, so a network-position attacker **cannot** alter or complete a handshake; the practical effect is that a peer could send in plaintext what should have been encrypted without rustls rejecting the connection. This is macrdp's own TLS stack (every client connection terminates here), which is why it's the headline of this release. Functionally the same bug as Go's CVE-2025-61730.
- **Security: `cryptoki` 0.12.0 → 0.12.1 (RUSTSEC-2026-0286).** `cryptoki` treated the `CKA_ALLOWED_MECHANISMS` `ulValueLen` **byte** count as a `CK_MECHANISM_TYPE` **element** count, so a valid non-empty attribute returned through the safe `Session::get_attributes` API could construct an out-of-bounds slice — a crash, or disclosure of adjacent heap words. Reaches macrdp transitively through `sspi` → `ironrdp-connector`.
- **Security: `h2` 0.4.14 → 0.4.16 (RUSTSEC-2026-0258).**
- **Housekeeping: `chacha20` 0.10.1 → 0.10.2.** 0.10.0 and 0.10.1 were **yanked** — not for a vulnerability, but for a correctness bug (an SSE4.1 intrinsic used in the SSE2 backend of the RNG and legacy 64-bit-counter variants, RustCrypto/stream-ciphers#580). The failure mode is an illegal instruction on an x86 CPU with SSE2 but without SSE4.1, so macrdp's exposure was nil — Apple Silicon never compiles those backends and every Intel Mac has SSE4.1 — but a yanked crate in the lockfile is a supply-chain signal worth clearing.
- **Consequential updates** pulled in by the rustls bump, all in the crypto provider beneath it: `aws-lc-rs` 1.16.3 → 1.18.1, `aws-lc-sys` 0.40.0 → 0.45.0, `rustls-webpki` 0.103.13 → 0.103.15.
- **The app-switcher HUD now looks like the native Cmd+Tab switcher (#185, @antonmos).** The `--app-switcher-hud` overlay — the switcher macrdp draws so the RDP client can see it — moves from its first-cut "spike" look to the system style: a light translucent slab (`.popover` material forced vibrant-light, continuous 28 px corner, hairline border), bigger icons that scale to fit the display (144 px for a few apps, shrinking to stay within ~80 % of the display width, floored at 32 px), and a subtler selected-icon ring. Opt-in as before; nothing changes unless `--app-switcher-hud` is passed.

Each dependency fix was verified against the CI-pinned `cargo-deny` on both invocations the workflow runs (the root tree and the standalone vendored `ironrdp-rdpeudp` lock), and the daily scheduled scan is green again after being red 2026-09-15 → 09-17.

## v0.9.6 — bug-fix patch: scroll-down regression + an unauthenticated accept-loop DoS

A bug-fix patch over v0.9.5, both fixes from @antonmos. It corrects **two things that shipped broken**: a scroll regression introduced by the v0.9.5 pin bump, and an unauthenticated remote DoS in the second-client-preemption path latent since v0.9.3.

- **Fix (regression): scroll-down is no longer inflated ~255× (#179).** v0.9.5's pin bump moved `ironrdp-pdu` past its *own* wheel-rotation decode fix (it now decodes the 9-bit `WheelRotationMask` as proper two's complement), but did not delete the vendored compensation (divergence 17) that existed only to correct the *old* buggy decode — so the compensation started **double-correcting**: a gentle downward tick (−1) became −255, a max-speed scroll, on every downward gesture, while upward scrolling (positive, untouched) stayed correct. That asymmetry — down runs away, up is fine — is the fingerprint (macrdp issue #113, reappearing in the opposite direction). Worst on the macOS Windows App's fine-grained ±1..±3 trackpad deltas; mstsc's whole ±120 notches were ~13 % too fast. Divergence 17 is **retired** (the delta now passes through unchanged), and a new **end-to-end round-trip test** (encode → decode → `MouseEvent`, both directions) pins the contract so a future pin bump that changes the decode fails in CI, not in a user's hands.
- **Fix (security): an unauthenticated remote client can no longer wedge the accept loop (#180).** The second-client-preemption path (added v0.9.3) awaited a candidate's negotiation **unbounded** — and that negotiation blocks on socket reads from a peer that has not yet authenticated. A single TCP connection that completed the handshake and then **sent nothing** parked the accept loop: accepts were already gated off for the rest of the session, and once the live session ended the loop blocked on the handoff await with no `select!` left — no accepts, no event drain, not even a `Quit`. One silent connection wedged the whole listener until the process restarted, and — like the v0.9.4 `find_size` DoS — the **health watchdog does not catch it** (the runtime stays healthy; only the accept loop is stuck). Fixed with two separate bounds: a 10 s cap on the negotiation itself and a 750 ms cap on the post-session-end handoff wait (the window where the loop services nothing), guarded by a regression test that reproduces the hang. **The same PR fixes two more preemption bugs** found alongside it: the server-global eviction event could be drained by — and disconnect — the *winner* of a takeover (stale events are now discarded before serving a winner), and the anti-storm re-preempt lockout was uncapped, permanently barring the feature's own headline case (a dropped client reclaiming its own stale session) — now capped at 30 s. All found by the automated reviewer on upstream #1476 and confirmed present in the vendored copy.

## v0.9.5 — maintenance: IronRDP pin bump + vendored-divergence shrink

A dependency-maintenance release. **No user-facing behavior change — the default runtime path is functionally unchanged;** it keeps macrdp current with upstream IronRDP and *retires* vendored divergence rather than adding it.

- **Maintenance: the IronRDP dependency pin was bumped `879ffed8` → `a5d1c682` (133 commits), and vendored divergence *shrank*.** No user-facing behavior change — the default runtime path is functionally unchanged; this keeps macrdp current with upstream and retires two vendored forks. Highlights: the vendored **`ironrdp-rdpeusb` fork is retired** (its lenient USB-3 caps decode landed upstream) and the USB URBDRC server (`src/rdpeusb.rs`) was ported to a5d1c682's split control/device PDUs — the **mstsc Xbox-controller redirect is live-verified on the bumped build**, proving the hard-won mstsc-strict interop fixes survived the port; the upstream API changes for honor-client-desktop-size, **rdpsnd format selection (#1359)** — the crate now owns it, so macrdp's local `choose_audio_format` divergence is gone — and the **egfx frame-ack signature (#1345)** are absorbed into `src/`; and **`vendor/ironrdp-async` (the v0.9.4 DoS guard) is dropped**, since a5d1c682 already carries upstream **#1515**'s `find_size` hardening — the framing DoS is now fixed upstream in the pin, not by a local vendor. Verified end-to-end on FreeRDP (CredSSP/audit, rdpsnd AAC, EGFX H.264) and mstsc (USB), plus the four in-tree abuse-fuzz harnesses (including the `find_size` decoder fuzz that motivated v0.9.4, and a new UDP-multitransport fuzz). **Soaked 27.4 h on the Mac mini before landing** (0 panics, 0 restarts, RSS bounded), alongside the full adversarial abuse suite — see [docs/pin-bump-soak-results.md](pin-bump-soak-results.md). Landed via PR #178.

## v0.9.4 — security hotfix: a pre-auth remote DoS in the RDP framing reader

A single-fix security release. **The default runtime path is otherwise unchanged** (no `src/` change — the fix is a vendored guard in the framing crate).

- **Fix (security): an unauthenticated remote client can no longer wedge the entire server with one malformed frame.** A 2-byte fast-path header (`04 00` / `00 00` — first byte `& 0b11 == 0`, length byte 0) made the vendored IronRDP framing reader (`ironrdp-async`'s `Framed::read_by_hint`) skip a **zero-length unmatched** PDU by reading `read_exact(0)` — no I/O, no forward progress, no `.await` yield — in an infinite loop, spinning a worker at 100% CPU **and wedging the acceptor's connection loop, so the whole server stops accepting = full outage**. It is reachable **before TLS/CredSSP**, so the connection-rate/lockout auth-guard never sees it, and the health-check watchdog misses it (the trivial runtime probe still runs on the other workers). macrdp now **vendors `ironrdp-async`** (a 4-file crate) at the current pin and guards `read_by_hint` to **fail on a zero-length unmatched PDU** — `Some((matched: false, length: 0))` → an `InvalidData` error → a clean per-connection rejection — instead of spinning. This is macrdp's own upstream PR **#1556** (commit `c541d09e`), complementing upstream **#1515**'s `find_size` hardening; either fix alone breaks the loop, and `ironrdp-async` is the lighter vendor. **Verified:** the exact 2-byte trigger fired ×10 at the fixed server left CPU at 0.0% (no spin, no pegged thread), the accept loop live (still accepting), and each connection cleanly rejected (the guard fires → `accept_begin failed` in the log). Found by the in-tree `soak_abuse3` decoder-fuzz harness (it had wedged a soak instance on the old build). The vendor dir drops when the IronRDP pin bumps past #1515 + #1556. See `vendor/ironrdp-async/CLAUDE.md`.

## v0.9.3 — storm-guard fix + the connection/input batch

A blank-recovery reliability fix plus four merged contributions (@antonmos). **The default runtime path is unchanged** except where noted; the headline is that the mstsc/Windows-App reconnect-blank loop can no longer run away.

- **Fix: the reconnect-blank drop loop now bounds instead of cycling forever (blank recovery).** The reconnect-storm guard (`MAX_CONSECUTIVE_DROPS`) is meant to stop an infinite drop → auto-reconnect → blank → drop loop, but its counter reset whenever a connection presented as few as `min_render_reports` (3) frames. A restart-while-connected reconnect-blank half-heals under the reactivation (a ~4-frame run) then relapses to black and is dropped — and that brief blip cleared the reset bar on **every** cycle, so the cap never tripped and the loop was infinite (live-repro'd on a Windows client over ZeroTier). The counter now resets only on an **established** connection (~5 s of *sustained* presentation — a genuine heal), so a brief-present-then-drop counts toward the cap, which trips after `MAX_CONSECUTIVE_DROPS` and ends the cycle (the session stays up with the "close+reopen your client" guidance). **Live-verified over ZeroTier:** the guard tripped at 3 drops with zero spurious resets, where the same path previously cycled indefinitely; the reset-on-brief-present logic is unit-tested (`storm_guard_should_reset`). Reverses a deliberately-documented-but-wrong earlier choice; removes the now-dead `ever_presented` method.
- **A second client now takes over the live session instead of hanging (#174, @antonmos).** `RdpServer::run` served one connection at a time, so a second client's connect sat unserved in the TCP backlog until the first ended — a silent hang. macrdp is single-console-session by design, so a newly-connecting client now **preempts** the live one — but only after it **fully authenticates** (real TLS, and CredSSP where the mode is Hybrid): an unauthenticated connection can never evict a live session (a cheaper "peek at the first bytes" gate was found to allow exactly that and was replaced). The candidate negotiates concurrently without touching the live connection's state (a cloned negotiation context + `Rc`-shared factories), and a just-evicted peer is briefly barred from bouncing back. Vendored `ironrdp-server` divergence (23); the mechanism is being discussed for upstream (Devolutions/IronRDP#1483).
- **Blank-recovery post-attempt heal-confirmation deadline (#175, @antonmos).** After a reactivation, the fallback drop could starve if the client emitted interleaved phantom nonzero-EDR reports (each resetting the consecutive-zero streak) or went QoE-silent. `QoeEvidence` now also tracks cumulative window tallies a phantom blip can't reset, and once a recovery attempt has run the session must show a sustained nonzero run within a deadline (`MACRDP_BLANK_RECOVERY_HEAL_CONFIRM_MS`, default 8 s) or the next attempt fires — gated on the client having acked frames since the attempt so an idle session is never mistaken for a starved blank. Complements the storm-guard fix above (the two gate opposite ends of the same loop).
- **`RelMove` + mouse edge-clamp (#176, @antonmos).** Relative mouse motion (trackpad-mode clients, e.g. the iOS Windows App) was silently dropped; it now applies the delta to the server cursor, clamped into the display. And `map_client_to_display` now clamps a mapped coordinate to the display's **last pixel** (`s-1`), not its size (`s`) — on a headless-vd layout `x==sw` was the *physical panel's first column*, so an overshooting client coordinate could walk the cursor off the vd onto the shielded panel (the "two live Docks" artifact). A correctness/confinement fix beyond the iOS hover-reveal case.
- **Clipboard pre-connect sync (#173, @antonmos).** Whatever was on the client's clipboard *before* connecting didn't reach the Mac pasteboard: the client's initial Format List triggered both a fetch of its clipboard and macrdp advertising the Mac's clipboard back, and under connect-time write contention the advertise could jump ahead of the client's own ack and corrupt its init handshake. macrdp now skips that one connect-time advertise (the pasteboard poller picks the Mac clipboard up shortly after).

## v0.9.2 — blank-recovery clean-presentation latch

A point release fixing a v0.9.1 regression in the mstsc/Windows-App reconnect-blank auto-recovery. **The default runtime path is unchanged**; only the blank detector's disarm logic changed.

- **Fix: a working session that presents fine but reports zero decode+render time is no longer force-dropped.** v0.9.1's #172 replaced the v0.9.0 one-way disarm latch (first nonzero EDR → detector off for the connection) with a *revocable* disarm, to catch a client that reported nonzero-EDR *while still black* after a reactivation. That regressed a client with the mirror behaviour — it **presents the desktop fine but reports `timeDiffEDR == 0` mid-session**, and its nonzero-EDR runs (3–14) never reach the "established" bar (40) — so the aggressive path force-dropped its working ~50 s sessions and the auto-reconnect cookie reconnected each time, producing a connect/disconnect loop on a session the user was actively using. Root cause: QoE decode+render-time is *bidirectionally* unreliable (one client class reports nonzero-while-black, another zero-while-presenting), so no EDR threshold separates them. The signal that does: **when** the nonzero run occurs. Fix (`src/h264.rs`): a durable **`presented_clean`** latch — a sustained nonzero-EDR run seen **before any recovery attempt has fired** (`attempts == 0`) proves the client painted the desktop at connect (it is not the reconnect-blank, which is black from frame one), so the detector latches off for the connection (the v0.9.0 behaviour, restored). The `attempts == 0` guard preserves #172: the blank client's nonzero-while-black flicker only appears *after* its reactivation, so the latch is withheld for it and the escalation still recovers it. **Live-verified:** a 6-minute session held (previously dropped every ~50 s) and a genuine reconnect-blank (`longest_render_run_before=0`) still self-healed. Trade-off: a genuine *mid-session* blackout on a cleanly-presented connection is no longer auto-recovered (an unconfirmed case) — `Ctrl+Alt+Shift+R` is the manual A/V-resync lever. Unit-tested (`blank_recovery_disarmed_by_clean_presentation`, `blank_recovery_clean_latch_does_not_shield_a_never_presented_blank`).
- **Known issue (deferred, not a regression): a blank-recovery *reactivation* un-blanks the `--capture-primary` physical panel.** With sessions no longer false-dropping, a genuine reconnect-blank heal (the bare core Deactivation–Reactivation) was observed to leave the physical primary showing the desktop — macOS resets the panels' gamma on the reconfiguration, and the recovery's same-size `Resize` skips the re-assert the live-resize path runs. Present since blank-recovery reactivation shipped (v0.8.27), only *noticed* now. A gamma-timing reblank fix was tried and was flaky, so it was reverted (kept on `wip/capture-primary-reblank-on-heal`); the robust fix is a shield-window helper (`--shield-primary` already avoids the whole class) and is deferred. See `docs/known-quirks.md`.

## v0.9.1 — the lockable-headless release

A new opt-in headless blanking mode that keeps the Mac lockable, a client-resolution feature for the virtual-display path, and a set of fixes. **The default runtime path is unchanged** (every functional change is opt-in, headless-only, or a client-specific corner case).

- **`--shield-primary` — an opt-in lockable headless blanking mode (#170; single-panel support #171, @antonmos).** A third headless mechanism alongside `--capture-primary`/`--detach-primary`, default OFF. Instead of gamma-blanking a captured panel (`--capture-primary`, which silently prevents the Mac from locking) or CGS-disabling it (`--detach-primary`, which macOS 26.x won't reliably re-enable — see #168 below), it covers each physical panel with an opaque black `NSPanel` drawn by a separate helper process (`gui/Sources/macrdpshield`, mirroring the `macrdphud` architecture — AppKit is main-thread-only and tokio owns main). Because no display is captured or disabled, **the Mac can still be locked**, and by default (`MACRDP_SHIELD_KEEP_PHYSICAL_MAIN=1`) the physical panel stays the system main so `loginwindow` draws the lock screen on it, visibly. It also has no ~250 ms resize flash (a window survives a display reconfiguration where a gamma LUT is reset by one). Config `PRIMARY_MODE=shield`. **Trade-off (kept, not hidden):** with the physical panel main, the remote desktop has no menu bar or Dock — they stay on the shielded panel — but it's usable via `Ctrl+Alt+G` to gather windows onto the visible display; and without capture the local pointer isn't confined (someone at the machine can move it, though clicks on the shield are swallowed). Engages on **single-panel auto-mirror hardware** (a MacBook with no external display) by breaking the vd→physical mirror + displacing the panel off the vd origin (#171), and **fails closed** — a failed engage re-mirrors and errors rather than leaving a visible desktop. New unauthenticated loopback IPC channel on `:40244` (same trust boundary as the other helper channels — do not expose off-loopback). Live-verified end-to-end on a second machine. Two adversarial reviews during development caught and fixed five real defects (an unacked IPC protocol that could report a shielded-but-visible desktop, a hotplugged-monitor gap, a bind-failure limp-on, a wedgeable accept loop, and blocking on the resize path).
- **Client-resolution auto-adopt on the `--virtual-display` path (#165, @antonmos).** The virtual display is now re-moded to the client's requested resolution at connect (and on live resize), so `--width`/`--height` are its *initial* size, not a pin — a phone and a laptop each get a crisp 1:1 desktop. `--no-client-resolution` restores the old fixed-size behavior. (Since the vd re-modes to match, captured == client, so there is no letterboxing on this path.)
- **Blank-recovery: sustained-EDR disarm + an established-session tier (#172, @antonmos).** The mstsc/Windows-App reconnect-blank detector's disarm was a one-way latch (`qoe_render_seen`) — the first nonzero decode+render report disarmed it forever, so a client that resumed reporting nonzero EDR *while still black* locked out the fallback drop that actually recovers it. It is now a pair of streaks: "presenting" requires the last N reports all nonzero (a brief blip no longer disarms) and any zero report re-arms it, and an **established** session (presented for ~5 s) tolerates that client's normal transient zero-EDR windows (with its own wall-clock bound) instead of being false-dropped. The connect-time reconnect-blank path is byte-for-byte unchanged; RTT scaling applies to the wall-clocks, not the presentation-quality bars. FreeRDP / QoE-less clients are untouched.
- **`Ctrl+Alt+G` gather now sweeps *mostly*-off-screen windows, not only fully-off ones.** The window-gather (headless modes) skipped any window overlapping the target display at all, so a window straddling the vd/physical boundary — mostly on the blanked panel, poking a sliver onto the vd — counted as "already visible" and was left half-cut. It now uses a majority-area test: a window is left alone only if ≥ half its area is already on the target. Fully-off windows still always move and fully-on ones still always stay.
- **`--detach-primary` restarts under launchd when macOS 26 can't re-enable the panel (#169, stopgap for #168).** On macOS 26.x the CGS app-scoped display *disable* is not reversible in-process (only the process exiting reverts it), so a `--detach-primary` disconnect could leave the built-in panel dark until the next manual restart. When headless (under launchd), macrdp now exits with a non-zero code (69) on that stuck-panel path so `KeepAlive` restarts a fresh process (~1 s, panel back). Inert on healthy hardware (the flag is only set when the re-enable actually fails) and for `--capture-primary`; off interactively. Config `DETACH_RESTART_ON_STUCK` / `MACRDP_DETACH_RESTART_ON_STUCK`. Live-verified on the 26.5.2 hardware that surfaced #168. This is a **stopgap, not a root fix** — issue #168 stays open.
- **iOS Windows App touch-mode taps land where you tap (#166, @antonmos).** A mouse PDU that carries a button flag also carries the pointer position, but the button event variants have no position field — so a client that sends a tap as a *single* button PDU with no preceding move (the iOS Windows App in touch mode) had its taps register at the previous cursor position. The button's position is now applied as a `Move` first. No-op for clients that already move-then-click (mstsc, the macOS Windows App). Vendored `ironrdp-server` divergence (21); a strong upstream candidate (bug filed as Devolutions/IronRDP#1466).
- **`--capture-primary` now warns, on every engage, that the Mac cannot be locked while it is engaged.** That mode blanks the physical panel by taking exclusive `CGDisplayCapture` of it, and `loginwindow` cannot draw its lock screen onto a captured display — so choosing Lock Screen (or ⌃⌘Q) silently no-ops and the machine stays unlocked behind the black panel (experimentally isolated across ~340 samples; `caffeinate` exonerated). The behaviour is unchanged — this is a **disclosure** fix, a `tracing::warn!` so an operator reading `macrdp.log` learns of it — plus the full write-up in `docs/known-quirks.md`. The real fix is `--shield-primary` above.
- **New doc: `docs/oss-rdp-server-comparison.md`** — the verified evidence behind macrdp's "first open-source RDP *server* to…" claims (presenting a client-redirected USB device, a working UDP multitransport data path, end-to-end client-webcam-as-native-camera — *that last one was refuted 2026-09-30, see below*), what **not** to claim, and an adversarial head-to-head against the closest peer (x6nux/macrdp). Read it before repeating any first-ness claim.

## v0.9.0 — the webcam release

*(First minor-version bump since the 0.8 series began — this one earns it.)*

**A webcam redirected from the client now presents as a real macOS camera.** Enable `--enable-camera-redirection` (config `ENABLE_CAMERA_REDIRECTION=1`), tick *Video capturing devices* in the client, and **"macrdp Camera"** appears in Photo Booth / Zoom / FaceTime / Teams showing the client's live webcam. As far as is known this makes macrdp the **first open-source RDP _server_ to present a client-redirected webcam as a native OS camera** *(**corrected 2026-09-30: it does not** — gnome-remote-desktop shipped the same end-to-end path on Linux in GNOME 50, 2026-02/03, before this release; what holds is "first on macOS", as far as is known. See `docs/oss-rdp-server-comparison.md` §3. The original wording is kept below as the historical record)* — precisely: FreeRDP *does* ship server-direction MS-RDPECAM code (`channels/rdpecam/server/`), so this is not the first server-side implementation of the protocol; but that code is a channel endpoint that hands raw samples to a callback without decoding them or registering an OS device, so the first-ness is the end-to-end decode-and-present path — and it's the path that actually works for **mstsc**, which routes webcams over MS-RDPECAM and refuses the raw-USB reads (`0x8007001f`) the USB-redirection path would need. **Opt-in and default OFF; the default runtime path is byte-identical when off.**

The pipeline, end to end: H.264 samples arrive over the MS-RDPECAM `RDCamera` DVC (plain TCP) → **VideoToolbox** decodes them to `420v` `CVPixelBuffer`s → macrdp (as a CoreMediaIO *client*) enqueues those onto the **sink stream of a CoreMediaIO Camera system extension**, IOSurface-backed so the handoff is **zero-copy** → the extension forwards them to its source stream, which is what apps see. Live-verified on real mstsc at 1080p/~30 fps with **zero dropped frames**.

- **Phase 1 — MS-RDPECAM negotiation.** The full server-side state machine (enumerate → open the client-named per-device channel → ActivateDevice → StreamList → media-type negotiation picking H.264 → StartStreams → the SampleRequest↔SampleResponse pull loop), in the vendored `ironrdp-server` (divergence 19) mirroring FreeRDP's `rdpecam` server. Samples flow over TCP, so UDP is **not** a prerequisite.
- **Phase 2 — decode.** `src/camera/decode.rs` reframes the Annex-B access units to AVCC and decodes via `VTDecompressionSession`.
- **Phase 3 — the macOS camera.** A hand-assembled (**no Xcode**) `.systemextension` built from a plain SwiftPM target, signed + notarized and activated from the menu-bar controller ("Enable macrdp Camera…"). Setup — the one-time Apple-portal artifacts, the build command, activation, and verification — is in **[docs/camera-extension-setup.md](camera-extension-setup.md)**.
- **Four silent CMIO failure modes** were found and are written up in that runbook, because every one of them fails with *no error at all*: the `.systemextension` filename must equal its bundle id; `CMIOExtensionClient.signingID` is literally the string `"unknown"` (so sink-producer authentication is impossible, and a rejecting hook surfaces to the producer as a bogus `-4`); **`kCMIOStreamPropertyDirection` is inverted** from its documented meaning, and starting the wrong stream *returns success* while nothing ever drains the queue; and macOS will not replace a same-`CFBundleVersion` system extension. Also: a CMIO extension's `os_log` is invisible without `sudo`.
- Decode diagnostics (raw H.264 + PNG frame dumps to `$TMPDIR`) are now **opt-in** behind `MACRDP_CAMERA_DUMP=1`, and `--enable-camera-redirection` is documented in the CLI reference.

**Caveat:** presenting the camera needs the system extension installed + activated once, which requires the signed/notarized build (the entitlement is self-serviceable — no Apple approval). Without it macrdp still negotiates and decodes; it simply has no camera to feed. Migrating the camera channel to UDP is scoped but deferred — TCP carries it fine.

## v0.8.40 — the headless-laptop release

Three fixes for daily headless-laptop use (`--virtual-display` + `--capture-primary`/`--detach-primary`), plus a new which-client audit signal. **The default runtime path is unchanged; the first three are opt-in or headless-only.**

- **Windows follow you between local and remote (`--restore-windows-on-disconnect`, opt-in).** By default the virtual display is process-lifetime, so on disconnect its windows stay stranded on the (now off-screen) virtual display — invisible on a laptop's built-in panel until you reconnect. With this flag (config `RESTORE_WINDOWS_ON_DISCONNECT=1`), the last-client disconnect sweeps those windows back onto the built-in screen (Mac usable locally) and a reconnect auto-gathers them onto the virtual display the client sees (no `Ctrl+Alt+G` needed). Default off — a remote-only server still wants windows to stay on the vd so a reconnect lands with them in place. Reuses the `Ctrl+Alt+G` gather machinery; live-verified (6 windows swept home on disconnect). (#164)
- **The Dock no longer disappears on disconnect.** A follow-on to the v0.8.39 Dock fix: `CapturedPrimary::install` persists "the virtual display is the main display" into the WindowServer's session store (`ConfigureForSession`), but `drop` was reverting the arrangement only process-scoped (`ConfigureForAppOnly`) — so on disconnect the store still said the vd was main while the physical panel went back to `(0,0)`, and the Dock/menu bar *sometimes* followed the phantom vd off-screen. `drop` now persists the restore too (symmetric with install), so the store agrees the physical is main again. Crash-safety unchanged. Live-verified across repeated disconnects. (#164)
- **`--capture-primary` blanking survives a live resize.** A live re-mode (`applySettings` when the client maximizes / moves to a different-resolution monitor) is a display reconfiguration, and macOS resets the gamma tables on one — un-blanking the physical panel (which v0.8.39 keeps engaged across the resize, so nothing re-applied the gamma → the panel *stayed* on the desktop). macrdp now re-asserts the all-black gamma after the re-mode and after each post-resize window-gather sweep, so the panel reliably goes black again. **Known residual (documented):** a brief ~250 ms desktop flash *while the re-mode is in flight* — macOS shows the desktop during the reconfiguration and won't let a gamma write stick until it commits, so gamma blanking fundamentally can't cover that window (the only fix would be a black shield-window helper process, deemed not worth it for a local-panel flash during an intentional resize). (#164)
- **Client fingerprint in the audit log (`event="fingerprint"`).** A new per-connection audit record naming which RDP client connected — `client_name` (hostname) / `rdp_version` / `client_build` / `platform` — surfaced from the RDP handshake, in the human-readable log and (opt-in) the SIEM JSON stream. Fingerprinting, not authentication (a client can claim anything), but enough to tell clients apart at a glance: **mstsc** reports the machine's real Windows build + `WINDOWS/WINDOWS_NT`; **FreeRDP** hardcodes build 2600 + `UNIX`; **Thincast** = build 18363 + `UNSPECIFIED`. Live-verified on mstsc + Thincast. (#163)

## v0.8.39 — the smooth-resize release

Polish for live client-driven resize (the v0.8.37 feature) on the **headless** path (`--virtual-display` + `--capture-primary`/`--detach-primary`): resizing/maximizing the client window — including dragging between monitors of different resolutions — is now smooth and consistent. Scope is the headless resize path only; **the default runtime path is unchanged.**

- **No more session re-cycle on resize (flicker + sound cut).** A live resize needs a core deactivation–reactivation (the resolution genuinely changes), and the headless overlay watcher used to read the reactivation's brief session-count flap (1→0→1) as a real disconnect — dropping and re-engaging the headless capture (a visible gamma flicker) and restarting audio. The watcher now **polls for the session to come back** (up to a 2.5 s grace) instead of tearing down on the transient zero; only a count that *stays* zero is a real disconnect. The flap gap is variable (~0.5–0.9 s — it includes the virtual-display re-mode), which is why an earlier fixed-delay debounce wasn't enough. (#160)
- **The Dock and your windows now stay put across a resize.** Two stacked fixes: **(1) Root cause** — the headless mode places the virtual display at `(0,0)` to make it the system *main* display (that's what anchors the menu bar + Dock to it), but did so with a process-scoped, never-persisted setting (`ConfigureForAppOnly`), so **every re-mode re-derived the arrangement from the WindowServer's session store** — which still said "physical is main" — snapping the vd off `(0,0)`: the Dock jumped to the blanked physical panel and a variable-timing window relayout kept re-stranding app windows. Now the placement is **persisted for the session** (`ConfigureForSession`), so a re-mode has nothing to snap back to; crash-safety is unchanged (capture/gamma stay process-scoped, and a dead process's vanishing vd makes the physical main again automatically). **(2)** After each re-mode, macrdp re-asserts the vd as main (a now-no-op drift-catcher) and **auto-gathers** any window stranded off the re-moded display — the same sweep as `Ctrl+Alt+G`, run automatically because a resize is exactly when you expect your windows to follow. (#162, closes #161)
- Live-verified end-to-end on real mstsc over capture-primary: repeated maximize + drag-between-monitors with the Dock staying, windows staying, minimal sound interruption, and zero arrangement drift in the log.

## v0.8.38 — the A/V resync hotkey

A small feature release: an on-demand hotkey to recover a session that's gone stale after a long idle — a blanked screen and/or drifted audio — without disconnecting. **The default runtime path is unchanged.**

- **`Ctrl+Alt+Shift+R` — on-demand A/V resync.** An mstsc session left idle for hours can go stale on the client side: the picture blanks and the audio drifts (Windows' `audiodg` buffers playback downstream where the server can't observe it, so auto-detection is a dead end). This adds a manual lever you press when you *see* the drift — the **video** path forces a clean IDR keyframe to repaint the stale presentation, and the **audio** path rebuilds its capture stream so the client's drifted backlog drains and re-syncs (the same effect as a minimize→unminimize). No disconnect. Always-on like the existing `Ctrl+Alt+G` gather-windows hotkey, and Win-key-free so mstsc forwards it. Live-verified on real mstsc: un-blanked smoothly, audio resynced, zero flicker. The video deliberately uses an IDR rather than the heavier core reactivation — the reactivation un-blanks too, but on the `--virtual-display`/`--capture-primary` headless path it cascades into a visible ~1–2 s session re-cycle; the IDR is lighter and flicker-free.

## v0.8.37 — live resize + the webcam stall watchdog

Two additions on opt-in paths: the session can now **resize live when the client drags its window** (MS-RDPEDISP), and a **redirected USB webcam that freezes now recovers on its own** instead of staying stuck. **The default runtime path is unchanged.**

- **Live client-driven resize (MS-RDPEDISP), all session modes.** When the client resizes its window, macrdp re-negotiates the session at the new size on the fly — driving a core Deactivation–Reactivation (the same in-place machinery the mstsc blank-recovery uses) and, on a `--virtual-display`, re-moding the display like a monitor changing resolution. It's debounced, so a drag settles to a single reactivation. Verified live on **Windows App for macOS** (all session modes) and **FreeRDP**. On **mstsc it's a clean no-op** — DVC-level tracing confirmed mstsc doesn't emit the MS-RDPEDISP monitor-layout PDU on a window drag, so nothing changes there and there's no regression. Contributed by **Anton Mostovoy** (#155).
- **A frozen redirected USB webcam now self-recovers (stall watchdog).** A bulk webcam redirected over FreeRDP (`--enable-usb-redirection`, experimental / entitled build) could stream fine and then freeze after a while while the rest of the session kept working. The read-ahead engine delivers frame reads strictly in sequence order; a bulk read the client never completes — the camera stalls on the host (Linux USB autosuspend, a `uvcvideo` timeout, bandwidth) so its pending transfers hang — left a permanent gap with no timeout, so the stream wedged until the device was re-attached. A new `dispatch_source` watchdog detects a stream that's been waiting with no in-order data for `MACRDP_USB_STREAM_STALL_MS` (default 3000 ms; 0 disables), completes the waiting read with a zero-length transfer so macOS re-COMMITs the pipe, and re-engages read-ahead when the client resumes — turning a permanent freeze into a self-recovering hiccup (a permanently-dead camera becomes a bounded re-COMMIT retry loop instead of a silent freeze). Live-verified on FreeRDP + an A4Tech webcam: a client-side stall froze the picture, the watchdog fired at ~1.7–2.2 s, and the video resumed in Photo Booth with no disconnect or crash. The USB read-ahead knobs (`USB_STREAM_STALL_MS`, `USB_PREFETCH_DEPTH`) are now settable from `config.env`. The underlying trigger is client-side — the real fix for *why* a camera stalls is host-side (disable USB autosuspend) — this makes macrdp resilient to it. (#158)
- Docs: a new **Hotkeys** section in the README.

## v0.8.36 — the fork-workers removal

A cleanup release: it removes the experimental `--fork-workers` process model (superseded, and a net-negative for interactive mstsc) and lands opt-in, default-off groundwork for a future camera-redirection feature. **The default runtime path is unchanged** — single-process was already the default.

- **Removed the `--fork-workers` per-connection process model.** It ran a thin supervisor that `fork+exec`'d a fresh worker process per RDP connection (xrdp's model), built to dodge mstsc's H.264 EGFX reconnect-blank by giving each connection a fresh process. That blank has **self-healed in place since v0.8.27** — a bare core Deactivation–Reactivation (which preserves the EGFX channel/surface) plus the Server Auto-Reconnect Cookie — and an exhaustive live A/B found the process model was actually a *net-negative* for interactive mstsc: mstsc opens an abandoned extra TCP connection on each reconnect attempt, and because the supervisor serialized workers, that stalled the real connection's worker slot. Single-process + `--enable-h264` + blank-recovery + the auto-reconnect cookie is now the only, field-proven model. A stale `FORK_WORKERS=1` left in a deployed `config.env` is simply ignored (unknown key), so existing installs keep working; the GUI's "Per-connection workers" toggle is removed too. Net −756 lines (−691 in `main.rs`).
- **Experimental camera-redirection groundwork (Phase 0, opt-in, inert by default).** A new `--enable-camera-redirection` flag negotiates the MS-RDPECAM `RDCamera_Device_Enumerator` channel and logs the client announcing its redirected webcam — the protocol gate proving a modern mstsc/Win11 will hand macrdp a camera over MS-RDPECAM (the dedicated camera channel that generic USB redirection can't reach). It does **not** present a camera yet: no per-device stream, no macOS capture path. Nothing changes when the flag is off. This is groundwork for a future feature that presents a client's webcam as a native macOS camera.

## v0.8.35 — the USB read-ahead gate fix

A one-fix point release over v0.8.34. It reworks *how* the v0.8.34 gamepad fix distinguishes a streaming bulk endpoint from an HID interrupt endpoint, because v0.8.34's method silently broke the **webcam**. Scope is the opt-in USB feature only (`--enable-usb-redirection`, experimental / entitled-build-only); nothing else changes.

- **v0.8.34 fixed the gamepad but broke the bulk webcam.** v0.8.34 scoped the bulk-IN read-ahead engine (added in v0.8.30 for webcam streaming) to *true* BULK endpoints by pushing the client's `SelectConfiguration` `is_bulk` flag into the virtual host controller. That kept the gamepad's interrupt-IN pipe off the streaming path — but a **UVC video endpoint is frequently reported over the wire with `is_bulk=false`** (measured 69 of 81 times on a redirected A4Tech cam), so the declared-type gate *wrongly excluded the webcam*: read-ahead never engaged, so the video pipe ran dry and there was no image.
- **Fix: gate read-ahead on the transfer's read LENGTH, not its declared type.** Read length is a reliable physical signal where the declared transfer type is not — a webcam's streaming bulk read is tens of KB (102656 B observed), while an HID interrupt-IN poll is at most `wMaxPacketSize` (64 B). The read-ahead gate now engages only when the read is ≥ 512 B, so the webcam's large reads stream (byte-identical to the known-good v0.8.33 path) while the gamepad's tiny polls stay serial. Moving that size check up into the ring-walk gate — not just inside the engage step, where v0.8.30–0.8.33 had it — is what stops an interrupt endpoint's control flow from diverging into the streaming branch in the first place. The now-unneeded `is_bulk` plumbing is removed.
- Live-verified: the redirected Xbox controller's buttons work (1140 input reports, pipe stayed serial) and the webcam's read-ahead engages (`readLen=102656`, depth 4). Note that whether *mstsc* actually delivers a redirected webcam's frames is a client-side matter — mstsc prefers its dedicated camera-redirection channel and can refuse the raw-USB transfers (`0x8007001f`); the FreeRDP bulk-webcam path (the one originally verified in v0.8.30) is unchanged.

## v0.8.34 — the gamepad-input fix

A one-fix point release over v0.8.33. It repairs a real regression in **USB redirection** (`--enable-usb-redirection`, experimental / opt-in / entitled-build-only): a redirected **HID gamepad enumerated but its buttons did nothing** — broken since v0.8.30 and present in v0.8.31/32/33. Nothing outside the opt-in USB feature changes.

- **Redirected HID input works again.** A client-redirected Xbox controller would appear on the Mac (visible in `ioreg`, macOS binding its own gamepad driver, descriptors and `SelectConfiguration` and endpoint pipes all succeeding) while **no button or stick input registered** — and the device would periodically drop and re-enumerate. Its interrupt-IN input reports were arriving roughly **once every 20 seconds** instead of every ~8 ms.
- **Cause: the bulk-IN read-ahead engine (added in v0.8.30 for webcam streaming) was matching interrupt endpoints.** Its "is this a streaming bulk-IN pipe?" test was *address-only* — a non-EP0 IN endpoint carrying a normal transfer — which an **interrupt-IN pipe also satisfies** (an HID input-report endpoint is exactly that; only isochronous transfers carry a distinct message type). macOS double-buffers interrupt endpoints too, so its re-doorbell of the still-unadvanced transfer-ring head pushed the gamepad into the streaming branch instead of the plain "skip the duplicate, the outstanding transfer's completion will re-walk the ring" path. A large-read threshold stopped the read-ahead *stream* from actually engaging on a 64-byte report — which is why the bug hid for four releases — but the control flow had already diverged, so the pipe was only serviced when something else happened to force a ring re-walk.
- **Fix: gate read-ahead on the endpoint's real transfer type.** The server already learns each endpoint's true type authoritatively from the client's `SelectConfiguration` pipe info; it now hands that to the virtual host controller (before the kernel creates the endpoints, so it is always known before the first ring walk). An unrecognized endpoint defaults to *not* bulk, so the fail-safe is the serial path. Mass storage and the bulk UVC webcam keep read-ahead exactly as before; interrupt endpoints can no longer enter the streaming path at all.
- Live-verified on a real redirected Xbox controller (`045e:0b12`): steady input, no dropouts, no re-enumeration.

## v0.8.33 — the audit-forwarding release

A SIEM/SOC observability roll-up over v0.8.32. It turns macrdp's existing security audit events into a structured stream a log collector can forward, adds an explicit authentication-outcome event, and guards the whole path with an end-to-end CI test. **No change to the default runtime path — everything here is opt-in and default-off, and the default path is byte-identical when it's off.**

- **Opt-in structured JSON audit stream for SIEM/SOC forwarding.** macrdp already emits a per-connection security audit event (accept / reject / disconnect, with source IP+port, reason, and outcome) on a `macrdp::audit` tracing target. Point `--audit-file PATH` (or `MACRDP_AUDIT_JSON=1`, config `AUDIT_FILE`) at a file and those events are additionally written as **one JSON object per line** on a dedicated, self-rotating stream — a versioned (`schema_version`) contract a standard collector (Vector / Fluent Bit / rsyslog / Splunk UF) tails and forwards to a SIEM. macrdp deliberately does **not** speak network syslog itself: getting logs off-box reliably (TLS, buffering, backpressure) is the collector's job, and macOS has no first-class network-syslog daemon anyway. The human-readable `macrdp.log` audit lines are unchanged; the JSON file is an additional sink, emitted independent of `RUST_LOG` so a quiet operational filter never suppresses security events.
- **Explicit `event="auth"` login verdict.** A new audit event emitted the moment CredSSP/NLA resolves — `outcome="success"` when the client's credentials validate, or `"did_not_complete"` (with a short `reason`) when they don't — so a SOC sees the real authentication result instead of inferring it from the connection-duration heuristic. It fires once per connection, after the TLS upgrade (so a benign pre-TLS client blip can't produce a false failure). Single-process path; under `--fork-workers` the accept/disconnect audit is unchanged but no `auth` event is produced. Emitted for loopback too (audited, though guard-exempt).
- **Log-injection hardening of the audit `reason`.** The failure `reason` derives from an error produced while handling an *unauthenticated* client's exchange, and the human-readable logfmt sink writes fields verbatim — so an embedded newline could otherwise forge/split an audit line. The `reason` is now control-character-stripped (single-line printable token in both sinks) and length-bounded; it never contains credential material. The JSON sink was already escape-safe.
- **New documentation:** [`docs/audit-log.md`](audit-log.md) — a reader/analyst guide to every event and field with worked interpretation examples (normal session, wrong password, brute-force lockout, benign blip, loopback) — and [`docs/siem-forwarding.md`](siem-forwarding.md), with drop-in collector configs.
- **End-to-end CI coverage.** A new macOS CI job drives a real FreeRDP `+auth-only` CredSSP handshake (correct and wrong password) against a loopback server and asserts the JSON audit stream records the right accept/auth/disconnect events, outcomes, and correlation — a regression a `cargo test` can't catch (the test harness is TLS-only, no CredSSP). The reusable script is `scripts/test-audit-log.sh`.
- Also lands inert internal groundwork for isochronous USB endpoints (observe-only logging inside the experimental, opt-in, entitled-only USB-redirection feature) — no functional change.

## v0.8.32 — the security-hardening release

A security-focused roll-up over v0.8.31, plus two usability additions. No change to the default runtime path — the hardening is in the code that parses untrusted input and in the build/CI supply chain.

- **Fuzzed the network-facing decoders — found and fixed 3 real panics (#147, #149).** New `cargo-fuzz` harnesses over the two self-written protocol decoders a malicious client can reach: `ironrdp-rdpeudp` (the raw-UDP multitransport parser) came through ~250M executions clean, but `ironrdp-rdpeusb` (the URBDRC / USB-redirection PDU decoder) surfaced **three unchecked `read_slice` calls that panicked on a truncated PDU** (`TsUrbResult`, `IoControlCompletion`, `TsUsbdInterfaceInfoResult`) — an attacker-influenced panic on a decode path, now bounded with the same `ensure_size!` guard the sibling decoders use (107M executions clean after). Both harnesses live in-tree as regression guards. Low severity in practice (the USB DVC is post-NLA + opt-in + entitled-only), but a decode path must never panic. The rdpeusb fixes turned out to already be fixed upstream in a later refactor, so they drop on the next pin bump (#150).
- **`--max-client-size` operator cap on the client-requested resolution (#153).** Closes the one residual from the security-code audit: on the client-resolution auto-adopt path an authenticated client could request up to the protocol maximum 8192×8192 — a ~256 MB BGRA framebuffer per frame. `--max-client-size WxH` (config `MAX_CLIENT_SIZE`) clamps an in-band request per-dimension to the operator ceiling; out-of-band garbage stays refused outright. Opt-in, byte-identical when unset, end-to-end tested (a real IronRDP client at 1920×1080 under a 1280×800 cap negotiates 1280×800). Mirrors upstream IronRDP #1404, so it drops onto that API on the pin bump.
- **Bounded the smart-card loopback bridge + documented the trust boundary (#148).** The IFD-bridge `CMD_TRANSMIT` allocated on an unbounded wire `u32` (a 4 GB local-DoS); now capped at `MAX_APDU_LEN` before allocation. The three optional feature-gated helper channels (smart-card `:40242`, drive-redirection NFS mount, app-switcher HUD `:40243`) are unauthenticated loopback IPC by design — the trust boundary (a hostile *local* process is out of scope, the single-user desktop model) is now documented in the macOS notes rather than left implicit.
- **Scheduled dependency-vulnerability scanning (#146).** A daily `cargo-deny` CI job (advisories + bans + sources), separate from the main test workflow and hardened against being its own supply-chain surface (pinned tooling, egress-blocked runner). The frozen-IronRDP-pin threat model needs a scheduled scan, not just push/PR — a new advisory against a pinned transitive dep would otherwise go unnoticed.
- **`--alt-backtick-switch`: Option+` cycles the current app's windows (#145).** The Option-key analogue of `--alt-tab-switch`, for clients that forward Alt+` but gate the Windows-key combos. Also fixes the frontmost-app detection the Cmd+`/Option+` window cycle uses under `--virtual-display`/`--capture-primary` — it now reads the system-wide AX focused application (real WindowServer focus, which reflects macrdp's own activations) instead of the `NSWorkspace` value that goes stale in headless modes. (Contributed by Anton Mostovoy.)
- **Blank-recovery + auto-reconnect tunables are now `config.env` keys (#152).** The `MACRDP_BLANK_RECOVERY_*` family and `MACRDP_AUTO_RECONNECT` join the friendly config bridge, so disabling or tuning blank recovery (e.g. `BLANK_RECOVERY=0` for an overlay-link profile) no longer requires editing the LaunchAgent plist's `EnvironmentVariables`.
- **Virtual-display descriptor serial derived from the pid (#154).** `CGVirtualDisplayDescriptor.serialNum` was hardcoded to `1`, so two concurrent `macrdp` virtual displays (a scratch instance alongside the deployed one, or two installs) collided on the vendor/product/serial triple and the second was rejected outright. Now per-process. Also records a HiDPI dead-end investigation for `--virtual-display` (three `CGVirtualDisplaySettings.hiDPI` mechanisms live-tested on macOS 26.4, all negative) so it isn't re-attempted. (Contributed by Anton Mostovoy.)

## v0.8.31 — the gamepad-resilience release

A one-fix point release over v0.8.30 (the webcam release), hardening HID/gamepad USB redirection. A redirected USB device's **interrupt-IN endpoint** — e.g. an Xbox controller's input-report pipe — no longer goes dead when the client fails a single interrupt read. mstsc intermittently completes an interrupt read with `hresult 0x8007001f` (`ERROR_GEN_FAILURE`) while the device channel is still open; surfacing that as an endpoint STALL made the macOS class driver give up polling the pipe, so the gamepad "hung" after a few seconds. The server now treats a **channel-still-open transient failure on an interrupt endpoint as an empty poll** (0 bytes, success) so the OS keeps the pipe alive and re-polls — matching interrupt "no data ready" semantics (one dropped input report is imperceptible; the next poll gets fresh controller state). Scoped strictly to interrupt endpoints (`is_bulk == false`): mass-storage **bulk** pipes keep the strict stall so a real bulk error surfaces and a short read never corrupts a transfer, and link death (`channel closed`) stays fatal so teardown proceeds. Everything else in v0.8.30 is unchanged. (Field note: a physically **loose or jostled USB cable** produces the same dead-gamepad symptom — a genuine disconnect + re-enumeration — and is *not* software-fixable; reseat the cable. In the log a cable disconnect shows as `status=11` → `endpoint created ep=0x00` re-enumeration, which this fix correctly leaves alone.)

## v0.8.30 — the webcam release

A **bulk USB webcam redirected over FreeRDP now streams live video** into the Mac session (`--enable-usb-redirection`, entitled build) — as far as is known a first for any open-source RDP *server*. Verified live: an A4Tech FHD 1080P PC Camera (`09da:2692`, whose VideoStreaming endpoint is **bulk**, not isochronous) shows smooth moving video in Photo Booth on the Mac. The blocker turned out to be **USB read-depth starvation**, not the (separate, mstsc-only) camera-channel limitation: macOS double/triple-buffers a streaming bulk-IN endpoint — it queues several concurrent reads so the device's pipe never runs dry — but the user-space host controller's transfer ring exposes only **one** transfer at a time, so serving reads one-at-a-time *starved* the camera (it produced no data and macOS tore the stream down and retried in a loop), while the earlier behavior of re-forwarding the same read for depth dropped half the frame data (corrupt). macrdp now runs a **bulk-IN read-ahead engine**: it keeps several `bulk_transfer_in` reads in flight to the client at once (`MACRDP_USB_PREFETCH_DEPTH`, default 4), decoupled from the ring and buffered in **sequence order**, then hands one chunk to each ring transfer as it comes up — restoring the device's read depth with no data loss. It engages only for large streaming reads that show concurrent demand, so **mass storage** (regression-verified still byte-exact) and **interrupt/HID** endpoints (the redirected gamepad) are unaffected and stay on the serial path. Isochronous webcams remain unsupported (this camera is bulk); mstsc still can't stream a webcam over USB redirection (it routes camera video to a separate camera-redirection channel — a distinct future feature). No change to the default path — the whole feature stays inert unless the entitled build is used.

## v0.8.29 — the stability release

A bug-fix roll-up over v0.8.28 — four independent fixes, no new features.

- **Clipboard use-after-free crash fixed (#144).** A rare `SIGSEGV` during clipboard churn (in `-[NSPasteboard _updateTypeCacheIfNeeded]`) was root-caused to unsynchronized multi-threaded access of the process-global, non-thread-safe `NSPasteboard`: the change-count/advertise poller reading `pasteboardItems()`/`types()` could overlap a `clearContents`/`writeObjects` writer (paste / download / disconnect-teardown) and corrupt the type cache. Every pasteboard accessor now serializes behind a single process-global guard, with the check-then-clear paths holding it across the whole read-modify-write.
- **Scroll-wheel runaway on the macOS Windows App fixed (issue #113 / #140).** Scrolling *down* in the Windows App instantly jumped to the bottom of the page ("like pressing End"). Root cause: `ironrdp-pdu` decodes MS-RDPBCGR's 9-bit wheel-rotation field as sign-magnitude instead of two's complement (the `WHEEL_NEGATIVE` bit *is* the sign bit), so the client's gentle `-1..-3` trackpad deltas arrived as `-255..-253` — a max-speed scroll on every tick. mstsc masked it by scrolling in whole ±120 notches. Corrected at the vendored `ironrdp-server` handler (real fix filed upstream as Devolutions/IronRDP#1414/#1415), plus per-event delta accumulation so this client's fine-grained deltas aren't truncated to zero. Live-verified on the reporting client. (Contributed by Anton Mostovoy.)
- **Xbox controller Guide button no longer kills the USB-redirection session.** With `--enable-usb-redirection` and a redirected Xbox controller on mstsc, pressing the Guide/turn-on button disconnected the whole session: mstsc issues a `SET_FEATURE(DEVICE_REMOTE_WAKEUP)` control-OUT, which macrdp wrapped in a `TRANSFER_OUT_REQUEST` that the URBDRC codec rejects — and the encode error propagated out and tore the session down. Fixed by routing feature requests via `TRANSFER_IN` (matching real Windows) and making the URBDRC send path encode-tolerant, so no malformed URB can ever disconnect the session. HID/gamepad redirection is now verified on **both FreeRDP and mstsc** (a redirected Xbox controller is a live gamepad on the Mac).
- **`make-app.sh` dev signing now keeps TCC grants across rebuilds (#141).** Ad-hoc signing does *not* give a rebuild-stable identity (an ad-hoc signature has no certificate, so its designated requirement degrades to the binary's `cdhash`, which changes every rebuild and invalidates the Screen-Recording/Accessibility grants). `make-app.sh` now auto-prefers a local self-signed `macrdp-dev` code-signing identity when `CODESIGN_IDENTITY` is unset, making the requirement `identifier + certificate leaf` — stable across rebuilds. No change for explicit-identity (Developer ID / CI) builds. Docs corrected. (Contributed by Anton Mostovoy.)

## v0.8.28 — the gather-windows release

An on-demand hotkey — **`Ctrl+Alt+G`** (`Ctrl+Option+G` on macOS) — sweeps any window stranded **off** the virtual display back onto the display the RDP client sees. In the headless modes (`--capture-primary`/`--detach-primary`) the client sees the *virtual* display, which sits in a different region of the global coordinate space than the physical panel; a window opened on the physical panel before connecting — or one an app pops onto the primary mid-session — keeps its old coordinates and is invisible/unclickable over RDP. The hotkey walks each regular Dock app's windows via Accessibility (the grant macrdp already holds for input) and moves any window entirely off the target display to just inside its top-left; windows already (even partly) visible are left untouched. **Manual by design** — an on-connect auto-gather was built first and rejected as too surprising (it repositioned windows on every reconnect); the hotkey puts the user in control. The chord is deliberately Win-key-free so mstsc forwards it, and it's not a system shortcut on either OS. No-op when there's no virtual display. Live-verified on real mstsc over a `--capture-primary` session.

## v0.8.27 — the reconnect-blank-cracked release

The mstsc **reconnect-blank is fixed at last** — a client-side EGFX surface-retention bug that had been documented as "not server-fixable" for months (mstsc retains its output surface across an in-process reconnect and composites the stale one → black screen; the only recovery was to fully close and reopen the mstsc window). The breakthrough: on a detected blank, the server sends a bare RDP **core Deactivation–Reactivation** (Server Deactivate All → new Demand Active) that **preserves the EGFX channel and surface** — no surface delete, no channel close, no graphics reset (all of which were exhaustively proven client-fatal in prior attempts). Re-running just the core capability handshake makes mstsc **re-map its retained surface and present again, in place, with no disconnect**. **Live-verified on real mstsc/WiFi: 9/9 blanks healed across two runs, EDR=0 → presenting in ~1-2 s, zero drops.** It's the default recovery action now (a connection drop is only the fallback if the reactivation ever fails to heal). Detection was also sped up with a wall-clock fast-path so a static blank heals in **~4 s** instead of the previous ~70 s. Still RTT-gated and QoE-gated, so FreeRDP and high-latency links are untouched. **`--fork-workers` is no longer needed** for reconnect reliability (and stays a net-negative for interactive mstsc — see v0.8.26 notes); single-process + `--enable-h264` + blank-recovery is the recommended interactive config. Implementation is a zero-vendored-change injection (a no-op `DisplayUpdate::Resize` to the current size reuses the server's existing reactivation path).

## v0.8.26 — the roaming-client release

UDP multitransport now configures and cleans up after itself, so the UDP switches (`--enable-udp-multitransport`, `--enable-lossy-audio`) are **safe to leave permanently enabled on a client that moves between networks**. (1) **RTT-gated offer**: the server measures each connection's TCP round-trip time at accept and simply never offers UDP to links at/above ~80 ms — LAN/WiFi sessions get the loss-resilient UDP audio path, VPN/ZeroTier/mobile sessions run plain TCP from the first byte with no tunnel to wedge. (2) **Tunnel-lifecycle hardening**: an ended session's abandoned tunnel now retires quietly instead of triggering the 10-minute offer cooldown (a false cooldown that silently downgraded healthy-LAN reconnects); a tunnel that wedged *before* its session ended is still correctly adjudicated as dead so the reset-cycle protection can't be evaded; offer cookies are evicted on every connection end (previously leaked one registry entry per failed handshake, with a zombie-peer window); and all three peer-removal paths lower the shared tunnel flag so audio can never route into a nonexistent tunnel. (3) **`--fork-workers` parity**: workers sample the link RTT themselves, so the link-aware features (blank-recovery gate, bitrate seeding) apply under the per-connection-process model too. 

## v0.8.25 — the resilient-link release

three session-killers fixed, all live-verified over ZeroTier (including over a mobile connection). (1) **Oversized-cursor fix**: macOS "shake to locate" (or any enlarged pointer) at Retina backing pixels overflowed the RDP pointer PDU's 64 KB mask limit, and the encode error tore down the whole session — the sprite is now downscaled to fit, aspect- and hotspot-exact. (2) **Link-aware blank recovery**: the server samples the kernel's TCP RTT for every connection at accept; on fast links the mstsc reconnect-blank auto-heal works exactly as before, on slow links the evidence window scales with RTT, and past ~80 ms the force-drop is withheld — on high-latency links a *rendering* client reports zero render-time, so the old detector dropped working sessions every ~5 s and the repeated drops caused the very blank it exists to fix. (3) **RTT-seeded adaptive bitrate**: slow links start at ceiling/3 (6 → 2 Mbit) and climb as headroom allows, instead of overshooting a distant pipe for the first seconds. (4) **UDP tunnel-death detection**: a wedged multitransport tunnel now falls audio back to TCP within ~30 s and suppresses further UDP offers for a cooldown, so mstsc's ~60 s dead-tunnel reset reconnects as a stable plain-TCP session instead of cycling. 

## v0.8.24 — the remote-link release

(1) **RTT-aware rate control**: the `--adaptive-bitrate` controller now measures **standing queue delay** (each frame's ship→ack round trip minus the link's windowed-minimum RTT) instead of a frame count that conflated latency with congestion — a clean-but-distant link (VPN/ZeroTier at 200+ ms) keeps **full quality** instead of crater-climbing to 10 fps, a genuinely thin pipe degrades gracefully and converges to alive-and-in-sync (lab: standing queue drained 2.9 s → 45 ms on a saturated 500 Kbit link), and a **no-ack distress fallback** keeps the controller live even when a fully choked client stops acking entirely; IDR backoff now covers both transports. Verified on a real ZeroTier link. (2) **Windows App for Android support**: that client advertises EGFX with AVC disabled, and confirming-then-ignoring the pipeline was a protocol violation it hard-disconnected on ~2 s in — macrdp now declines the graphics pipeline at the channel level and serves legacy updates; verified on a real device. (3) **Blank recovery heals ~2× faster** (drop-first + a reconnect-storm guard; live-verified). (4) **A quieter server**: idle pollers park (0.0% CPU with no client), and per-mouse-move / per-frame WindowServer round-trips are throttled. Caveat shipped with it: `--enable-lossy-audio` is **LAN/WiFi-only** for now — over ZeroTier-class overlays its UDP tunnel can wedge and mstsc's ~60 s dead-tunnel timeout resets the session cyclically (fixed in v0.8.25 by tunnel-death detection; on main the offer is now also RTT-gated, so the switch is safe to leave on). 

## v0.8.23 — health-check watchdog

`launchd`'s `KeepAlive` only restarts macrdp on an outright *crash*; a process that's alive but **wedged** (a deadlocked async runtime, every worker thread blocked) would otherwise stay up and unreachable with nothing to revive it. The watchdog probes the runtime from a dedicated OS thread (which keeps ticking even when the runtime is stuck) and, on a sustained wedge, exits with a distinct code so `launchd` — or the `--fork-workers` supervisor — restarts a fresh process. Conservative by default (a wedge must persist ~90 s before a bounce, so load spikes never trip it), on when running headless under launchd, and env-tunable (`MACRDP_HEALTHCHECK*`); it closes the last reliability gap `KeepAlive` couldn't. 

## v0.8.22 — automatic mstsc reconnect-blank recovery

A reconnecting `mstsc` that lands on its own stale retained surface (decodes every frame but never composites — the long-standing "black screen on reconnect with `--enable-h264`") is now **auto-detected and healed with no user action**. Detection reads the client's own QoE Frame Acknowledge `TimeDiffEDR` (decode+render time): a blank session reports it as zero on every frame while a rendering one shows nonzero within ~200 ms — a signal proven by decrypted-pcap comparison and verified live. On detection the server drops the connection (straight away by default — the non-destructive fresh-surface remap was verified never to heal `mstsc` and is now opt-in via `MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS`); a **Server Auto-Reconnect Cookie** (MS-RDPBCGR ARC) then makes `mstsc` reconnect *itself* and the fresh connection renders, with a consecutive-drop cap so a truly-stuck client gets clear guidance instead of a reconnect loop. Default on (`MACRDP_BLANK_RECOVERY=0` / `MACRDP_AUTO_RECONNECT=0` to disable); pairs with `--fork-workers`. 

## v0.8.15–v0.8.21 — the congestion-responsive rate-control arc

under packet loss an H.264 session now degrades gracefully instead of freezing. **`--adaptive-bitrate`** runs an AIMD controller (standing queue delay — ship→ack RTT minus the windowed-minimum link RTT, EWMA-smoothed — + hysteresis + a 3-zone hold) on **both** the UDP tunnel and the TCP path, so `--bitrate` is a ceiling that backs off under congestion; once it bottoms out, a **frame-rate floor** sheds fps (never to zero) so video stays choppy-but-steady-and-in-sync rather than freezing. An **EGFX-over-UDP watchdog** auto-de-migrates a wedged reliable UDP tunnel back to TCP (incl. proactively on minimize/restore). And **`--enable-lossy-audio`** streams RDPSND over a lossy UDP/DTLS tunnel with 1+1 redundancy (each datagram sent twice → p→p² loss) — soak-verified smooth on real mstsc at 5/10/15% loss where single-send glitches. All verified on real mstsc; every switch is opt-in, default (TCP) behavior unchanged. 

- **v0.8.21 — auth-guard false-lockout fix (#115).** Surfaced by the Tier 2.4 soak: the connection guard counted a legitimately *reconnecting* client (e.g. mstsc after a reconnect-blank or a flaky link) as a failed attempt and could lock it out. Only a connection that errors **and** fails within the fail-fast window (`MACRDP_GUARD_FAILFAST_SECS`, ~3 s — never authenticated, the brute-force signature) now counts toward a lockout; see the auth-hardening section of `docs/cli.md`.

## Earlier milestones

**`--enable-udp-multitransport`** (first known OSS RDP *server* with a working UDP data path) in v0.8.15; **`--fork-workers`** (per-connection worker processes, xrdp's model — reconnecting `mstsc` renders instead of going blank) in v0.8.13; `--map-ctrl-to-cmd` in v0.8.10; the generic-USB-redirection [feasibility writeup](usb-redirection-feasibility.md) in v0.8.8; the visual [app-switcher HUD](configuration.md) (`--app-switcher-hud`) in v0.8.3. See [CLAUDE.md](../CLAUDE.md) for what's wired up, what isn't, and known quirks.
