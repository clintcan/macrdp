# TODO / work queue

A living checklist of what's open, deferred, or parked. Detail lives in the
linked docs / vendored `CLAUDE.md`s / commit history — this is just the index of
"what's currently to be made." Keep it pruned: move items to *Done* only briefly,
then delete; promote a parked item to *In flight* when work actually starts.

## In flight (needs an action)

- [ ] **Signing moved to the new Developer ID certificate (2026-12-11); renew it before 2028-01-09.**
  The new certificate (G2 intermediate, SHA-1 `DBB38262…C795`) is the only Developer ID identity on
  the signing Mac now; the old one (expiring 2027-02-01) was removed from the Keychain, not revoked,
  so everything already shipped stays valid. The three provisioning profiles were regenerated for it
  (local copies `macrdpprov3`, `macrdpprovcontroller2`, `macrdpprovcameracontroller2`; use these for the
  `-usb` DMG), and a full signed build with them was checked (the USB-entitled server and the
  controller launch). Notarized releases with it: v0.19.4, v0.19.5 and v0.19.6. The new certificate
  lasts 13 months, not 5 years: renew in December 2027, and regenerate the profiles again then.
- [x] **1.0 — released as v1.0.0 (2026-12-30).** The gates held: weeks of only patch releases
  (v0.19.0 on 2026-12-16, patches through v0.19.6); the compatibility promise
  (`docs/compatibility.md`) with its code prerequisites (#410/#412) and its lists checked against the
  code (#444); the paste fix (#422). Merged for 1.0 after v0.19.6, each live-verified on the mini:
  #433, #413, #440; also #439, #441, #442, #452, #463. The release candidate (main at 5e82abb, server
  code unchanged since apart from `--help` texts) ran a 48 h soak on the mini: 49 h 47 m, one process
  throughout, 0 panics, 0 errors, 15 warnings of known kinds, memory 22–123 MB with no growth.
  Still pending from before: the CVE numbers for the three published advisories (if none by early
  January, ask MITRE and give the GHSA as the existing advisory). Next: the post-1.0 drafts below
  and the held outside PRs (#379, #435, #409, #415, #425, wakewon's).
- [x] **1.0.1 — released (2026-12-31).** A security release: GHSA-g36r-c8rw-374p (UDP listener:
  unauthenticated peers) and GHSA-j32f-wvfp-g73x (auto-unlock per-key lock check; smart-card reset,
  bridge protocol 3), both found in internal testing on 2026-12-30; plus #459, #460, #461, #462,
  #469, #472. Live-verified on the mini. Not live-tested: the smart-card reset itself (unit tests).
- [x] **1.0.3 — released (2027-01-01).** A security release: GHSA-fqq4-j52r-g448 (fast user switching:
  input and auto-unlock reached the account on the screen; reported by jed-smallwood). Plus #409 (antonmos),
  #479 (#456), #480. Still open: antonmos #473, #474, #476. Follow-up from GHSA-fqq4: a background macrdp's
  other cross-session effects (cursor warp home, the lock-on-disconnect screensaver, the virtual display).
- [x] **1.0.2 — released (2026-12-31).** Contributor fixes: #415, #435 (antonmos), #477 (jed-smallwood,
  the first Intel fix accepted), #391, #443 (wakewon). Still open from antonmos: #409 and #473 (waiting on
  rebases), then #474 and #476.
- [ ] **The 2026-12-16 mini freeze: follow-up.** Root cause likely, not proven: the server runs on the
  main thread and a synchronous call there never returned (WindowServer logged `universalaccessd`
  failing its pings from the session's connect; on the mini it fails them all day, with or without a
  session, so it is a background factor). #401 (released in v0.19.1; 10+ h on the mini with no false
  restart) turns a repeat into a restart plus
  `~/Library/Logs/macrdp-stall-<time>.txt`. When one appears, read the main thread's stack and move
  that call off the server thread (Cmd+` and Cmd+Space moved to their own thread on 2026-12-18;
  still on it: the Ctrl→Cmd front-app check, the switcher's front-app lookup and first-press process
  scan). Not caught by #401: a server future
  waiting forever on an `await`.
- [ ] **Upstream IronRDP to pick up at the next pin bump** (reviewed 2026-12-18; most by Marc-André Moreau
  of Devolutions). None retires one of our divergences.
  - #2840 (open): `DisplayContext::max_pointer_size`. At our pin a pointer above the client's limit
    (32, or 96) is dropped silently unless the client negotiated 384×384 (known-quirks, oversized
    cursor note); clamp `cursor/mod.rs::clamp_pointer_size` to it. Before then, worth logging each
    client's large-pointer flags at connect to see which clients are affected.
  - #2839 (open): Windows App on Windows over RemoteFX (bitmap path) disconnected on the second frame
    when offered both RemoteFX flavours; we advertise both. A free fix, nothing to change here.
  - #2695 (merged): `DisplayUpdate::GraphicsResize`, a live resize without a full reactivation (try
    for live resize on the headless paths after mstsc and multi-monitor tests); a reactivation no
    longer calls `request_initial_size`, so `suppress_next_adopt` and `AdoptResetHook` become dead
    code. `DisplayUpdate::Resize` still reactivates, so blank recovery's bare reactivation is
    unaffected.
  - #2845 (open): `ironrdp-keyboard-layout`, Windows layouts emulated from scancodes. Could replace
    most of `keyboard_layout.rs` for Windows clients (keep the Mac-client exception and auto-unlock's
    `reverse_map`); check the tables' licensing first.
  - Breaking: #2730 adds EGFX `CapabilitySet::V12_1`/`V12_2` (not non-exhaustive), so
    `h264.rs::caps_indicate_avc`'s exhaustive match needs arms (false). Rebase friction in the
    acceptor from #2699 (sspi 0.24) and #2716 (time zone) where divergences (7)/(8) live, and in dvc
    `server.rs` from #2642. Others' breaking server PRs to check: #2737, #2656, #2632/#2654/#2682,
    #2379, #2724 (extended monitor data, divergence 36).
  - Free fixes: #2642 (data before a DVC's Create Response no longer ends the session), #2643, #2621.
- [ ] **Pin bump to fork `ea42b9bd4`** (fork PR #13 merged 2026-12-13, divergence 35: the connect-time
  auto-detect phase becomes opt-in, the bandwidth figure comes from the session's large writes, and
  the first result goes out without waiting for a tick; first picture ~1.8 s sooner on a slow link).
  The macrdp side: `conn_test::network_autodetect_reports_the_connect_time_bandwidth` expects the
  burst (opt in there or rewrite it); keep the phase off in `main.rs`; reword the burst in the
  controller caption ("a short burst at login"), `docs/cli.md` and divergence (35) in
  `docs/ironrdp-divergences.md`; a Windows 11 mstsc or Windows App check. rophy may send it.
- [ ] **#374, camera half:** list "macrdp Camera" only during a session (the mic half is #380). macrdp
  would signal the camera extension at connect and disconnect, and the extension adds or removes its
  device. Needs a reboot per test (a changed extension loads only after a restart).
- [ ] **Outside PRs waiting on their authors.** wakewon: #378 (per-connection virtual displays),
  #379 (RemoteFX Progressive, on hold), #391.
- [ ] **Publish the two security advisories once their CVE IDs arrive** (requested for both; fixed in
  v0.16.0).
- [ ] **Mini housekeeping.** Server and controller are on v0.19.1 (since 2026-12-17; v0.19.0 backups
  `~/macrdp-0.19.0-app-bak` and `~/macrdp-0.19.0-controller-bak`). The older app backups in `~`
  (`macrdp-*-bak`, from v0.11.2 on) can go. Check that its "macrdp Microphone" driver is current (the
  session-only option, #380, needs the new one; updating it asks for an admin password).
  (`RUST_LOG` is back to info since 2026-12-11.)
- [ ] **Video stays blocky after a burst of congestion** (known issue in the v0.16/v0.17 notes): the
  adaptive bitrate can stay low for a while afterwards. Investigate from the mini's logs like the audio
  bug; on an all-wired setup a fixed bitrate avoids it. A live resize now restarts the controller at
  the configured bitrate (#411). That did not stop mstsc's protocol errors when its window moves
  between monitors: the low bitrate was a symptom (known-quirks, the 0xd06 note).
- [ ] **mstsc 0xd06 after moving between monitors: confirm the ClearCodec sequence fix.** The
  refinement restarted its sequence number at 0 on every ResetGraphics (each live resize), against
  MS-RDPEGFX 2.2.4.1 (known-quirks, the 0xd06 note). The fix runs on the mini since 2026-12-19
  10:46 UTC with lossless text back on (the `LOSSLESS_TEXT=0` test is over; config backup
  `config.env.before-pr419`): 13 resizes clean so far. Keep using it for a few days; a
  `GfxEventDecodingW2S1PduFailed` in Event Viewer or a 0xd06 drop ~40 s after a move would mean
  it isn't the whole story. For certainty, debug logging for the refinement shows each frame sent
  after a resize. The controller has a switch for it now (Settings › Media › Sharp text).
- [ ] **A library target (`src/lib.rs`) so other programs can embed macrdp** (capture, encoding,
  input, the auth guard), with the binary as one user of it. Not started.
- [ ] **IronRDP:** #2663 (the RDPEUDP final ACK) awaits review. Upstream candidate: the public
  `TcpConnectionSource` + `IncomingConnection::map_stream` from fork commit 19770200 (added for
  `--relay-socket`; would retire part of divergence 15).
- [ ] **CI flake:** `conn_test::a_bare_connect_does_not_replace_the_live_h264_context` ("Connection
  reset by peer", seen once on macOS CI): fix the port-probe race.

- [ ] **LaunchAgent ProcessType: #331 and #335 merged** (Start/Restart reload an agent still loaded
  as a daemon). The mini runs main + #335 since 2026-11-30 (v0.12.0-32-gc575c0d; the controller
  upgraded its plist itself; rollback `~/macrdp-0.12.0-apps-bak`).

- [ ] **Fast connect: #337 + follow-ups #338 merged 2026-11-30.** Mini, first connects: EGFX ready 7.0 ->
  1.2-1.6 s, first picture 7.5 -> ~5 s. Live-testing found three follow-ups, all in #338: the start-up
  backoff (fast link + Unknown trend = Flat below the 400 ms ceiling), surfaces recreated after a mid-session
  EGFX re-advertise (mstsc re-advertised 55 ms after a soft-sync: black desktop; **not yet seen live
  since the fix**), audio rebound when it started during the display setup (no sound all session; the
  rebind fired on both test connects). #339: the controller keeps the plist's EnvironmentVariables.
  The mini runs main (v0.12.0-44-gb48a642 + a Linux-only build attribute). Next targets: the re-size
  (~2 s), the arrangement (~1 s), ScreenCaptureKit's first sample after the re-size (1.4-2.9 s).

- [ ] **Two-monitor squeeze = mstsc Smart sizing (2026-11-30, reproduced with trace logging).** The
  user turned Smart sizing off; if a two-monitor connect still comes up squeezed, it's something else
  (see the known-quirks note). Documented in the manual's Common setups and Troubleshooting.

- [ ] **Blank modes (#323, #328 merged): try a `--shield-primary` session** — a right-side Dock appears
  at the remote screen's right edge, all four hot corners work, and both stay so after the client
  resizes the window. Unverified: an auto-hidden menu bar.

- [ ] **Check v0.12.0's new settings live on the mini.** Released 2026-11-27 after a clean 54 h soak
  of v0.11.2; the mini runs it (`VD_HIDPI=auto`, `MAIN_DISPLAY_WHILE_CONNECTED=1`, `RUST_LOG=info`;
  rollback: `~/macrdp-0.11.2-apps-bak`, `~/com.clintcan.macrdp.plist.pre-v0.12.0.bak`,
  `~/config.env.pre-v0.12.0.bak`). Checked 2026-11-27: Windows App for macOS over ZeroTier (one
  monitor, 1x, H.264 V10.7) — the virtual display is main (Dock seen remotely) and HiDPI (3024x1898,
  looks like 1512x949). Also at 2x (Windows App "Optimize for Retina" on, same link): re-mode to
  3024x1898 ui_scale=2, H.264 at 3024x1898, ~3 s from login to picture; "acceptable", video sometimes
  choppy while the adaptive bitrate adjusts (176 ms, 1 Mbit/s seed, 3 Mbit/s ceiling; TCP back-pressure
  logged). Still to check: two monitors, 2x on the LAN, mstsc with the UDP audio flow on the LAN,
  takeovers. Its camera extension is
  still the identical 0.11.1 build (no code change since July), left in place.

- [ ] **Watch: mstsc loses sound after a long idle with the client PC's screen asleep (2026-11-26).**
  Seen once on the mini (v0.11.2 soak build, audio over the lossy UDP tunnel, session up ~2 h): sound
  gone on playing YouTube again; video fine; came back later on its own. Not the screen-sleep mute (that
  flag pauses video and audio together). Either the lossy UDP tunnel died during the idle (audio sent
  into it, unheard) or the PC's audio engine stayed asleep. Nothing at info level tells them apart.
  Next time: keep playing, check the mini's UDP send/ack traffic live, then try Ctrl+Alt+Shift+R (sound
  back = server side). After the soak: an info line every few minutes with audio sent per path and the
  UDP tunnel's last client ack.

- [ ] **Slow first connect after a restart: remaining part (2026-11-25).** #303 fixed the re-mode
  (last-session-size) and the blank-detector misfire. Still open: (3) below.
  Auth to first frame 15.8 s on the first connect after a macrdp restart, 0.4-0.7 s on the next two.
  The first needs the virtual display re-moded from `VD_WIDTH`x`VD_HEIGHT` (1920x1080) to the
  client's size; then ScreenCaptureKit took 5.4 s to start the capture and 4.4 s more for its first
  frame, and the blank detector misfired (its clocks start at EGFX ready, the first frame came 6 s
  later) and added a reactivation. The capture start also blocks the server's event loop ("PDU
  dispatch stalled" up to 1.7 s). Fixes, after the v0.11.2 soak: (1) create the display at the last
  served size, saved across restarts; (2) start the blank detector's clocks at the first frame sent;
  (3) start the capture off the event loop, and find why SCK is slow after a re-mode (the same
  slowness as the multi-monitor in-place re-layout's "opening the captures").

- [ ] **Open PRs and issues — review state (as of 2026-11-25; no open PRs).** Labels track it: `waiting on author` = the
  contributor owes a change; everything else is ours. v0.10.10 released 2026-11-24 (#274 #276–#291 merged
  11-21→24; #275 closed).
  - **Issues:** #237 ("can't connect unless already logged in") is answered and covered in the README; left
    open as an enhancement. #244 (universal binary and Intel support) needs a
    decision on whether to build for Intel.
  - **zhangyxXyz/macrdp** (Seiun Zhang's fork): worth inviting PRs for screenshots as images, clipboard
    I/O off the connection loop, `mkdtemp` staging, capture-stop recovery, `SACLockScreenImmediate` for
    `--lock-on-disconnect`, and an opt-in File Provider paste. Not its power-default flip (`caffeinate
    -ims`) or per-session virtual display without live evidence.
  - **Upstream IronRDP (2026-12-03):** open issues #2489 (ours: server-side connect-time auto-detect,
    divergence (35)) and #2514 (ours: cliprdr's `initiate_file_copy` length check and silent renumbering),
    no maintainer replies yet. Retired at the fc998f1c fork rebase (#350): #2465 (30), #2535 (37),
    #2577 (18), #2590 (14), #2604 (20 + acceptor 4), #2606 (acceptor 5). #2477 (zrip for QOIZ) merged
    2026-11-30. Next upstream candidate: a public TCP connection source with an RTT hook (retires (15)).
  - **Cursor:** honour macOS's hidden flag without hiding the pointer while typing (Firefox's full-screen
    video; see known-quirks and the saved patch).

- [ ] **Watch: connect-time A/V desync (picture behind sound until a minimize/restore).** Correlates with
  video on TCP. Not reproduced on v0.10.5 (queue 2–60 ms in two sessions); the mini logs
  `macrdp::h264=debug` so the next real occurrence shows whether a 1–2 s video backlog came with it.
  **2026-11-22:** seen on Windows App on Windows (TCP only), on both v0.10.9 and #276's build: a small
  offset at connect, which the user judged to be audio late rather than video. The A/V resync hotkey fixed it
  every time and reported 0 unacked frames each time, so there was no video backlog on the server side. Not a
  regression; next step is the audio side (client playback buffer start, or the first waves' timing).

- [ ] **Watch: network auto-detect and A/V drift.** In one LAN session with auto-detect on (2026-11-24,
  v0.10.10), the picture fell steadily behind the sound on both mstsc and Windows App within about 20 s. A
  repeat on the same build, with the mini's disk and CPU logged (idle), showed no drift, and nor did a build
  without IronRDP's in-session bandwidth measurement, so the cause is unknown; that first session's video also
  queued up to 364 ms on TCP. Auto-detect is on by default from the next release; the mini runs it. If the
  drift recurs, A/B with `NETWORK_AUTODETECT=0`, and suspect the in-session measurement, which on this base
  brackets single EGFX writes (upstream #2021).

- [ ] **CI waits on macOS runners.** GitHub's macOS runner shortage cancelled or queued jobs for hours
  around the v0.10.10 release. Options: merge the macOS "audit log" job into the macOS test job (one macOS
  runner per run instead of two), skip CI for docs-only changes, and build the release archives locally
  as the notarized DMG already is (then `release.yml` would no longer need a macOS runner). Keep PR CI on
  GitHub: it checks contributors' code, and a self-hosted runner is unsafe for a public repo's fork PRs.

- [ ] **Next toolchain bump:** clippy on Rust 1.98 flags `chunks_exact_to_as_chunks` in our code (reported
  by rophy on #228). We pin 1.95, so CI is unaffected until then.

## Deferred — scoped, not started

- [ ] **After 1.0, in this order (from a comparison with another macOS RDP server, 2026-12-27):**
  *Status 2026-12-29, all drafts: 1 is #461; 2 is #464, in Settings › Connection rather than the
  setup guide; 3 is #465; 4 has its design agreed in #467 (for 1.1); 5 not started. Also drafted:
  the on-demand microphone (#453) as #466, Title Case (#436) as #462.*
- [ ] **On-demand camera, after 1.0 (seen 2026-12-30).** With camera redirection on, the client streams
  its camera for the whole session (its light stays on) even when no Mac app uses "macrdp Camera":
  the device channel runs Activate → StartStreams at once, and the extension forwards whatever
  arrives. Plan, as for the microphone (#466): the camera extension exposes how many apps watch its
  output (a read-only custom property; the device's "running somewhere" can't be used, since
  macrdp's own feed counts as running), macrdp polls it, and the camera code stops the client's
  camera a few seconds after the last app stops and starts it again on the next (StopStreams /
  StartStreams, or Deactivate / Activate if a client keeps its light on while merely activated:
  to check live on mstsc and Windows App). Needs a camera-extension update (one approval, a
  reboot per test round) and a small change in our own camera code in the IronRDP fork. Drafted
  as #470 (stacked on #466) with clintcan/IronRDP#16; the live checks above are still to do.
  1. **Mouse back/forward buttons.** IronRDP already advertises extended-mouse support and delivers
     `MouseButton::X1`/`X2`, but `input.rs` handles only left, right and middle, so the client's back
     and forward clicks go nowhere. Post them as macOS buttons 3 and 4 (other-mouse events with the
     button number set). Small, macrdp-only; 1.0.x.
  2. **The server certificate's fingerprint in the setup guide**, so a user can check the client's
     first "unknown certificate" warning instead of clicking through it. Controller UI.
  3. **Export Diagnostics** in the controller: one zip of the logs, `config.env` and versions, with
     secrets removed and client addresses optionally masked, to attach to an issue.
  4. **An RDP password separate from the Mac login password (opt-in, 1.1).** Today NLA checks the
     Mac account password, so a leaked RDP password also opens the Mac, the Keychain and `sudo`, and
     the stored secret is the login password. With a separate password (its own Keychain item) and
     auto-unlock off, the login password needn't be stored at all; auto-unlock would keep needing it.
     Changes the auth model, so opt-in in 1.x, possibly the default in 2.0.
  5. **An address allowlist (opt-in), and a startup warning for public addresses.** The default
     listen address is already loopback only (`127.0.0.1:3390`); this is for people who open it to the
     LAN (`0.0.0.0`) and then forward the port. Accept only the local network and listed ranges (e.g.
     Tailscale's 100.64.0.0/10, a ZeroTier network), applied to the relay socket's reported address too. Not a default: connecting over the internet on purpose
     must keep working under the compatibility promise. Log a warning when a connection comes from a
     public address while no allowlist is set.
- [ ] **Title Case for buttons, menu items and window titles (#436).** Settings labels stay in sentence
  case, as in System Settings. Not in Title Case today: "Add app…", "Clear list", "Refresh status",
  "Edit config.env directly…", "Keep default trigger", "Set Up Remote Desktop preset", and the window
  titles "Set up macrdp" and "Choose an app to keep Ctrl unmapped in". The English strings are also the
  lookup keys of the translations, so the four tables change together. After 1.0.
- [ ] **A slider in the ChatGPT app reverts over macrdp (#437).** Clicks, drags and the arrow keys all
  revert it. #433 (mouse deltas, in 1.0) may fix the dragging; the reporter was asked to retest after
  the next release, reporting each separately. The arrow keys suggest a second cause.
- [ ] **CI: GitHub Actions updates.** harden-runner was pinned at v2.19.4 for months, past the fix for
  its westus2 DNS bug (harden-runner#708, which dropped git and rustup in block mode); #439 moves it to
  v2.24.0. v2.24.1 (2026-12-18) can follow once it has been out a couple of weeks. Worth considering:
  a Dependabot config for the `github-actions` ecosystem only, so pinned actions get update PRs to
  review.

- [ ] **Pre-existing gaps found reviewing the 79e763a0 rebase (clintcan/IronRDP#3, 2026-11-21).** Not
  regressions; present on `macrdp` too. (a) After an in-place Deactivation-Reactivation (blank recovery), the
  UDP tunnel's inbound receiver isn't re-taken (`TunnelInbound::take` runs once per client loop), so data the
  client sends over the tunnel (EGFX acks once migrated) is dropped. (b) A connection that dies between cookie
  registration and `mt_on_finalized` leaves its tunnel-bound flag raised (cookie still evicted). (c) The camera
  enumerator has no per-connection cap on DEVICE_ADDED (URBDRC has `MAX_DEVICE_CHANNELS`). (d) The
  client-supplied hostname is logged with `%` (log injection).

- [ ] **Windows App (macOS) intermittently doesn't announce client copies to the server — pre-existing,
  NOT a pin-bump regression.** Found 2026-10-02 while live-testing the bump: after a copy on the MacBook,
  clicking into the Windows App session sometimes sends no CLIPRDR FormatList at all, so the mini never
  gets the text (the server logs nothing; the connect-time FormatList does arrive). A/B on the same
  route: bump build 2/5 sessions delivered, **v0.9.6 1/2 — same failure on the old build**. mini→client
  direction was fine throughout. Not yet known whether it's purely client-side or something macrdp's
  handshake could influence (e.g. the connect-time FormatList/ack ordering). Test gotcha: in Terminal,
  Cmd+V from Windows App arrives as Ctrl+V (`^V`; the Ctrl→Cmd remap is off in terminals) — paste via
  Edit → Paste, and reset the mini's pasteboard to a marker first, or a stale paste looks like success.

- [ ] **Microphone / audio-input redirection (MS-RDPEAI) — SHIPPED in v0.9.10 (experimental). Still open:
  adopt upstream `ironrdp-rdpeai` in place of our vendored `audin.rs` (divergence (25)), decided 2026-09-30
  below; the e258f6a0 bump didn't do it.** (Was: present the CLIENT's mic as a macOS input device.)
  Scoped 2026-07-27, prompted by the A4Tech FHD webcam (`09da:2692`) having a built-in mic:
  none of the three existing channels can carry it — **USB redirection** can't (USB audio streams over
  **isochronous** endpoints; macrdp's URBDRC path is bulk+interrupt only — the isoch gap; this cam's
  *video* only works because it's an unusual **bulk** UVC device), **camera redirection (MS-RDPECAM)**
  is **video-only**, and macrdp's audio today is **output-only** (RDPSND, Mac→client; `src/audio.rs`).
  The RDP-native answer is **MS-RDPEAI** — a **separate** DVC that captures the client's *default
  recording device at the OS audio layer* (so it sidesteps isoch-USB entirely: the client OS already
  drives the webcam mic and just forwards PCM). Together with camera redirection (video, shipped v0.9.0)
  this gives a **full remote webcam + mic**; they're independent channels. **Goal:** with
  `--enable-microphone-redirection` (opt-in, default OFF, byte-identical when off), the connecting
  client redirects its mic and **"macrdp Microphone"** appears as a real macOS *input* device that
  QuickTime / Zoom / Voice Memos / dictation can record from.
  - **Protocol side (server-direction MS-RDPEAI).** Dynamic virtual channel **`AUDIO_INPUT`** over
    DRDYNVC. macrdp is the **receiver/sink** (the client's mic is the source). Handshake mirrors RDPSND
    but reversed: `MSG_SNDIN_VERSION` (both ways) → `MSG_SNDIN_FORMATS` (server advertises the formats it
    accepts; client replies its subset) → `MSG_SNDIN_OPEN` / `MSG_SNDIN_OPEN_REPLY` (pick a format, open
    the recording) → client streams `MSG_SNDIN_DATA_INCOMING` + `MSG_SNDIN_DATA` (the PCM), with
    `MSG_SNDIN_FORMATCHANGE` as needed. **ironrdp has no server-side RDPEAI** (it has `ironrdp-rdpsnd`
    = output only), so this is new PDU work — a new vendored crate or an `ironrdp-server` module, wired
    through a **new factory seam** (`audin_factory`, mirroring the existing `sound_factory` / `gfx_factory`
    / `camera_factory` `Option<Box<dyn …>>` pattern — zero-overhead/no-op when the flag is off). Start with
    **PCM** (like the RDPSND default), add the client's compressed format later.
  - **macOS side (the hard, novel part — a virtual INPUT device).** There is **no self-serviceable CoreMediaIO
    equivalent for audio**, so the camera playbook does NOT copy 1:1. Two routes: **(A) `AudioServerPlugIn`**
    — a userspace Core Audio HAL plug-in (`.driver` bundle in `/Library/Audio/Plug-Ins/HAL/`, loaded by
    `coreaudiod`), **needs NO entitlement** but installs into a system dir (one privileged admin step — the
    same install pattern as the `ifd-handler`); reference impl is **BlackHole (GPL)** → write from scratch
    MIT/Apache like the IFD handler. **(B) `AudioDriverKit` System Extension** — modern, ships in the
    controller `.app` and activates like the camera extension, BUT needs the **restricted DriverKit
    entitlement** (Apple-granted, not self-serviceable — heavier than the camera's CMIO entitlement).
    **Recommend route A** (no entitlement; deployment cost is a privileged install, not an Apple grant).
    macrdp feeds received PCM into the plug-in via a **shared-memory ring** (the audio analogue of the CMIO
    sink stream), with **clock/drift handling** — the client mic clock vs the Mac audio clock will drift, so
    resample like `audio.rs` already does 48→44.1 (`rubato`), plus a small jitter buffer (RDPEAI over TCP).
  - **Phasing (mirror the camera feature):** **P0 ✅ DONE + LIVE-VERIFIED GREEN** (2026-09-01) — the
    `AUDIO_INPUT` handshake behind the flag, inert: negotiate + log the client streaming its mic, drop the
    audio (proved a real Win11 mstsc hands macrdp a continuous PCM mic stream over a server-direction DVC).
    **P1 ✅ DONE + LIVE-VERIFIED** (2026-09-01) — `MACRDP_MIC_DUMP=1` writes the received PCM to a WAV under
    `$TMPDIR` (`src/audin/wav_dump.rs`, behind the `AudinSampleSink` seam); verified real 17 s mono 44.1 kHz
    voice (peak 100 % / RMS 2803 / 72 % active). **P2 — the `AudioServerPlugIn` virtual mic** (route A, C, no
    entitlement), sub-phased: **P2a ✅ DONE + LIVE-VERIFIED GREEN** (2026-09-01) — the HAL plug-in skeleton presenting "macrdp
    Microphone" with an internal 440 Hz test tone (`audioplugin/macrdp_mic.c` + `packaging/make-audio-plugin.sh`
    + `packaging/install-audio-plugin.sh`); universal Developer-ID-signed bundle. **coreaudiod loads it, the
    device appears as a clean INPUT-only 2ch/44100/Virtual device, and it delivers the exact tone** — captured
    via ffmpeg/AVFoundation: 440 Hz (zero-crossings), −26.02 dBFS peak (= amplitude 0.05), pure sine (peak−RMS
    = 3.01 dB). Fixed live: scope-aware `Streams` (was reporting phantom output channels).
    **P2b — the shared-memory feed.** **P2b-0 ✅ DONE + VERIFIED** (2026-09-01) — proved a HAL plug-in inside
    coreaudiod's sandbox (user `_coreaudiod`) can read POSIX shm (`/macrdp_mic_ring`, 0666) written by an
    external different-user process (the one real P2b unknown). The plug-in drains the ring in `DoIOOperation`
    (overrun→drop to half-ring, underrun→silence), 440 Hz fallback otherwise. Proof via audio: a 220 Hz test
    writer → recorded 220 Hz @ −20 dB, not the fallback. **P2b-1 ✅ DONE + VERIFIED** (2026-09-01) — the real
    `SharedMemSink : AudinSampleSink` (`src/audin/shm_sink.rs`, byte-for-byte mirror of
    `audioplugin/macrdp_mic_ring.h`, PCM16 mono→Float32 stereo, release/acquire ordering; wired in
    `build_processor`: MIC_DUMP→WAV, else macOS→feed, else None). Verified client-free: a layout test pins the
    Rust struct to the C offsets, and feeding 330 Hz through the real sink recorded 330 Hz @ −20 dB off macrdp
    Microphone. **✅ FULL RDP CHAIN LIVE-VERIFIED + EAR-VERIFIED** (2026-09-01) — a real Win11 client's mic
    plays through macrdp Microphone as natural voice at normal pitch (user-confirmed via QuickTime). Fixed live:
    the macOS ftruncate-once shm quirk (`3ba1599` — 2nd ftruncate on reuse → EINVAL → silent tone fallback).
    **P2c ✅ DONE + VERIFIED** (2026-09-01) — plug-in no-feed output → SILENCE (verified idle = digital zeros,
    tone behind compile-time `MACRDP_MIC_FALLBACK_TONE`), and a latency bound (~0.75 s → ~100 ms, jitter-safe);
    live-verified no dropouts. Resample / drift deferred (mstsc uses 44100, none observed).
    **P3 — remaining before merge (status 2026-09-16):**
    - [x] CLI help: `--enable-microphone-redirection` no longer claims "Phase 0 protocol gate only" (`ec389e5`).
      The camera flag had the same stale text since v0.9.0, fixed in `0a6f13b`.
    - [x] Install-from-app embedding (2026-09-30, `94bd1ed`): `make-app.sh` embeds `macrdp-mic.driver` + its
      installer; the controller's Settings → Redirection → Microphone installs / updates / removes it
      (status compares build numbers). Verified end to end in the controller.
    - [ ] Disconnect cleanup + silence/mute handling.
    - [x] Docs (2026-09-30): mic entries in `docs/features.md`, `docs/cli.md`, `docs/configuration.md`,
      `docs/architecture.md`, a user guide section in `docs/audio.md` (linked from the README), the
      `config.env.example` keys, and the `--help` text (now points at the controller install).
    - [x] **2026-09-30 — the code-review findings verified and fixed (Mac side).** Confirmed + fixed: the shm
      ring is now version 2 — created only once the client negotiates the mic (never pre-auth), exclusively,
      **0644**, wiped + unlinked at session end, with a random session id; the plug-in maps it **read-only**
      (private read position), validates the header and indexes with compile-time sizes (the OOB read), maps
      and follows segments from a 1 s background timer (the never-retry bug), and never unmaps from `StopIO`
      (retired mappings are unmapped ≥500 ms later); `MACRDP_MIC_DUMP` uses the camera's `=1`/`true` rule and
      is bridged from `config.env`; `WavDumpSink` finalizes + resets on renegotiation; the Rust tests parse
      the C header's `#define`s and the header `_Static_assert`s the offsets; `micfeed_test.c` speaks v2; an
      `fstat` log read uninitialized memory. Trust boundary documented in `docs/macos-gotchas.md` (5): other
      local accounts can still READ a live stream — POSIX shm has no finer grant. Two macOS facts found on
      the way: `shm_open` applies its mode exactly (no umask) and `fchmod` fails with EINVAL on shm (the old
      `fchmod` was silently failing); `fstat` reports inode 0 for shm objects (hence the session id).
      **Needs a live re-test** (install the plug-in, record the device with a real client's mic).
      Deferred: the 250 ms latency-skip → a smoothing ramp (tuning, not a bug). The protocol-side findings
      (48 kHz advertisement, unchecked client format, version parsing) were fixed later the same day — see
      below.
    - [x] Renumbered vendored divergence (24) → (25) (2026-09-30); (24) stays reserved for PR #183.
    - [x] Protocol-side review findings fixed (2026-09-30): only 16-bit PCM 44.1 kHz advertised/accepted, the
      matching client entry opened by its index (was hard-coded 0), no Open without one, Format Change
      followed only to an acceptable format; version handling tidied. Tests in `src/audin/mod.rs`.
    - [ ] **Shipping AHEAD of the pin bump (decided 2026-09-30)** on divergence (25); adopt upstream
      `ironrdp-rdpeai` at the bump (port the sinks; the Mac side carries over).
    - [ ] **Decided 2026-09-30: adopt upstream's `ironrdp-rdpeai`** (#1645, merged 08-12; server integration
      #1946, merged 09-22 — both after our 08-03 pin) at the next IronRDP version bump, in place of the
      vendored `AudinServer`. (Superseded in part the same day: the mic ships ahead on divergence (25) —
      see the item above — and the switch to upstream happens at the bump.)
    - [x] Rebased onto `main` 2026-09-30 (20 commits; backup branch `feat/microphone-redirection-phase0-pre-p3`).
  - **Module placement:** new `src/audio_input/` (`mod.rs` = the `AUDIO_INPUT` DVC backend + factory/policy,
    `feed.rs` = the shared-memory producer into the HAL plug-in), mirroring `src/camera/`. The plug-in bundle:
    `gui/Sources/macrdpmic` (an `AudioServerPlugIn` `.driver`) + a `packaging/make-audio-plugin.sh` +
    `install-audio-plugin.sh` (privileged, like `install-ifd-handler.sh`).
  - **Client + verification:** **FreeRDP `/microphone`** (the `audin` channel) first — easiest to script,
    like the USB/camera FreeRDP-first bring-up; then **mstsc** "Remote audio → Settings → Record → *Record from
    this computer*" for the real-Windows path. Acceptance: select the **A4Tech webcam mic** as the client's
    default recording device → it shows as **"macrdp Microphone"** on the Mac → record in QuickTime → hear it.
  - **Effort:** comparable to the camera feature (medium–large: new protocol channel + new macOS virtual
    device + install/signing). The **`AudioServerPlugIn` + shared-memory feed + clock-drift** piece is the
    novel/risky part; the protocol side is well-trodden (RDPSND in reverse). **Biggest unknowns to resolve
    first:** confirm mstsc/FreeRDP actually stream the mic to a server-direction `AUDIO_INPUT` DVC (P0 GO/NO-GO),
    and that a from-scratch `AudioServerPlugIn` fed from an external process works without licensing the
    BlackHole source. Natural next capability after the camera work — a full webcam **and** mic remote setup.

- [x] **Camera redirection Phases 1–3 — SHIPPED in v0.9.0 (2026-07-20). The client's webcam IS a macOS camera.**
  Phase 0 protocol gate is LANDED + LIVE-VERIFIED GREEN (v0.8.39-era, f2d54e5: vendored server
  divergence (19) `rdcamera.rs` + `camera_factory` seam + `src/camera/MacCamera` +
  `--enable-camera-redirection`; real mstsc SelectVersion v2 → DEVICE_ADDED over MS-RDPECAM —
  proving a modern mstsc/Win11 hands us the webcam over the RDCamera DVC, the channel USB
  redirection can't reach). **Remaining = the real presentation work, ~multi-week:** (1) open the
  per-device stream channel; (2) media-type negotiation (the client offers H.264/MJPEG/uncompressed
  formats); (3) VideoToolbox H.264 decode of the incoming samples; (4) surface it as a macOS
  camera via a **CoreMediaIO Camera Extension** (self-serviceable entitlement; VT-decoded frames
  → CMIO). This is the standout next capability — gives mstsc webcam support the raw-USB path
  can't (mstsc refuses macrdp's bulk-video reads with 0x8007001f and routes real video over
  MS-RDPECAM instead). **Phase 1 DONE — LIVE-VERIFIED GREEN 2026-07-20** (on branch
  `feat/camera-redirection-phase1`, not yet merged to main): real mstsc streamed a redirected
  A4Tech webcam as **H.264 1080p over plain TCP DRDYNVC** (350+ frames, steady ~20 fps,
  ~18 KB/frame) — the full MS-RDPECAM server state machine (enumerate → open the client-named
  per-device channel → ActivateDevice → StreamList → media-type negotiation picking H.264 →
  StartStreams → the SampleRequest↔SampleResponse pull loop), mirroring FreeRDP's `rdpecam`
  server + the URBDRC per-device model (divergence 16). **GO/NO-GO answered GREEN: samples flow
  over TCP, so UDP (Phase 4) is NOT a prerequisite.** First known OSS RDP *server* to receive a
  webcam over MS-RDPECAM. **Phase 2 DONE — LIVE-VERIFIED GREEN 2026-07-20** (same branch):
  VideoToolbox decodes the webcam end-to-end — 500+ frames, zero errors, real color
  `CVPixelBuffer` at 1080p (the decoded grayscale-Y dump is the user's real camera view;
  color CVPixelBuffer, luma-only PNG). Both technical unknowns now GREEN (protocol over TCP +
  VT decode). **Phase 3 COMPLETE — LIVE-VERIFIED GREEN 2026-07-20**: a client webcam redirected over MS-RDPECAM now
  presents as a **live macOS camera** (Photo Booth, ~30 fps, zero dropped frames) via a hand-assembled
  (no-Xcode) CoreMediaIO Camera system extension — 3a activation + 3b sink feed + 3c 420v format, all green.
  As far as is known the first on macOS to present a client-redirected webcam as a native OS camera (NOT the first
  OSS RDP server overall — gnome-remote-desktop 50 did it earlier on Linux; corrected 2026-09-30).
  **Four silent CMIO failure modes were found and are documented in `docs/camera-extension-setup.md` — read
  it before touching this**: bundle filename must == bundle id; `signingID` is literally "unknown" (so sink
  producer auth is impossible and a rejecting hook surfaces as a bogus `-4`); `kCMIOStreamPropertyDirection`
  is INVERTED (pick the sink by NAME — starting the wrong stream returns SUCCESS and silently never drains);
  and macOS won't replace a same-CFBundleVersion extension (monotonic build number now). Extension `os_log`
  needs `sudo` to read. Remaining follow-ups (non-blocking): env-gate the Phase-2 $TMPDIR dumps; a controller
  "disable camera" menu item. **RELEASED as v0.9.0** (tag `efbe3d0`, published latest — the first minor bump since the 0.8 series began). Decode diagnostics are now opt-in behind `MACRDP_CAMERA_DUMP=1`; `--enable-camera-redirection` is documented in `docs/cli.md`. **Release gotcha worth remembering: the first tag failed CI** because a helper used from cross-platform code was `#[cfg(target_os = "macos")]` — a macOS-green clippy/test run cannot catch a Linux-stub break (no local Linux C toolchain). **Phase 4** (UDP migration) still scoped + deferred, low priority. Full plan +
  the live-debugged wire lessons: `~/.claude/plans/camera-redirection-phase1.md` +
  `docs/rdp-camera-redirection-feasibility.md` + [[project_camera_redirection_feasibility]].

- [x] **FreeRDP audio smoothness — server-side render-latency estimator — DROPPED 2026-07-20
  (built + tested, no perceptible benefit).** From the 2026-07-18 audio research: FreeRDP sends
  TWO WaveConfirms per wave and the server can measure the client play-out depth from them (mstsc
  sends one, so it can't). Phase 1 (observe-only harness, vendored `ironrdp-rdpsnd` fork) was GREEN
  — the signal tracked a 6%-loss stress link (depth 0.3ms→380ms, ship→play 4ms→15.5s) and proved
  the send-side drop-stale model MISSES a backlog living in the kernel socket buffer. Phase 2 (act:
  drop a wave when measured depth > threshold) was built + live-tested on Thincast + the shaper and
  **fired once the whole run** (the client's own buffering keeps the smoothed depth under threshold
  for the common PCM/self-managing case) and **sounded identical** to the no-drop run. Only
  FreeRDP-with-AAC has real value (its client overrun-dropper exempts AAC) — narrow, untested, not
  what's run here (mstsc can't use it). Not worth a vendored fork + hot-path divergence for zero
  audible benefit. **Branch + fork DELETED; main untouched (git pin intact).** The RESEARCH is the
  durable win and is retained (docs/known-quirks.md "Why mstsc audio is mostly smooth" +
  [[project_waveconfirm_not_playback_position]] + [[project_av_choppiness_contention]]).
  **Don't re-attempt without a specific "FreeRDP-AAC choppy under loss" complaint; even then
  `/sound:latency:<ms>` (client-side, zero divergence) is the first try.** Plan FINAL OUTCOME:
  `~/.claude/plans/freerdp-render-latency-estimator.md`.

- [~] **Perf: eliminate the per-capture full-frame `last_frame` memcpy — ASSESSED 2026-07-07,
  DEPRIORITIZED (don't re-propose as a win).** From the 2026-07-03 audit's one HIGH finding:
  `capture.rs` copies the whole BGRA frame into the flush-burst stash on every EGFX-accepted
  capture (~8 MB @1080p / ~24 MB @HiDPI × 60 fps ≈ 1.4 GB/s), read only when SCK goes idle.
  Fix shape (retain the SCK `CVPixelBuffer`, release the prior, re-lock during the flush burst)
  is FEASIBLE and refcount-correct — confirmed `CMSampleBuffer.image_buffer()` returns an
  independent retained ref (screencapturekit 2.1 Swift shim `Unmanaged.passRetained`),
  `CVPixelBuffer` is `Send+Sync` with `lock()`/`Drop`. **But the risk/reward doesn't justify it:**
  (1) reward is marginal — 1.4 GB/s is <1% of Apple-Silicon bandwidth; it removes ~200 µs
  (1080p) to ~600 µs (HiDPI) of capture-thread memcpy/frame (~1–4% of the 60 fps budget), and
  the capture thread isn't the bottleneck; (2) its sibling (CVPixelBufferPool for encoder input,
  [[project_cvpixelbufferpool_no_win_reverted]]) A/B'd at PARITY and was reverted — same
  fill-bound path, likely the same result here; (3) real risk — holding the retained buffer pins
  one IOSurface from SCK's recycle pool (macrdp doesn't set `queueDepth`, Apple default 3), the
  "blank after N frames" starvation class, mitigable only by a `queueDepth` bump (+~24 MB/slot);
  (4) it's a video hot-path (`next_update`) change, which project guidance says not to touch
  without a verified payoff. Revisit only if a HiDPI-under-contention smoothness problem is
  actually observed and traced to this copy. **Do NOT re-list as a "clean win."**
- [ ] **Perf (upstream candidates, vendored server — do NOT land as new divergences):** from
  the same audit: (a) `SharedWriter`/dispatch write coalescing — every fragment/event is its
  own `write_all` = 2 boxed futures + syscall + flush (`server.rs:2643` + git-pinned
  `ironrdp-tokio`), dozens–hundreds per EGFX batch; coalescing a batch into one write is a
  med-high win under load but touches the most sensitive path → propose upstream. (b) legacy
  bitmap encoder: fresh `vec![0; len*2]` per diff-rect + one `spawn_blocking` round-trip per
  rect (`encoder/mod.rs:520,337`) — reuse a scratch buffer + one `spawn_blocking` per update;
  legacy-clients-only, clean upstream PRs. NOT worth doing: RDPEUDP per-datagram allocs
  (inherent to sans-I/O design), NFS readdir pagination cache, UDP idle tick suppression.
- [ ] **Congestion-responsive encoder rate control + frame dropping** (highest-value
  video-under-loss work — helps BOTH the default TCP path and UDP). **P1 (adaptive bitrate)
  SHIPPED as #94; P2a (IDR backoff + ack-lag signal switch) SHIPPED 2026-06-29;
  P3 (controller runs on the TCP path too) SHIPPED 2026-06-29** (verified on real mstsc:
  with `--bitrate 8` on a pure-TCP session, clean connect via the cold-start guard, gentle
  8M↔5.6M sawtooth backoff/recovery under 5% TCP drop — see the feasibility doc "P3" note;
  ack-lag on TCP is a real but spiky/lower-amplitude signal, tuned via a ¾·max_frame_lag
  threshold). **EWMA smoothing + hysteresis + 3-zone hold SHIPPED 2026-06-29** (verified
  mstsc: per-spike sawtooth → one gentle step-and-recover per episode; A/V more in sync,
  catch-up speed-up cut, "video sometimes stops" gone — see feasibility doc). **P2b
  frame-rate floor SHIPPED 2026-06-29 (#102, verified mstsc):** once bitrate is pinned at
  the floor AND still congested, cap the effective fps (drop captures within `1/floor-fps`,
  default 10 fps, never zero) to shed packet load — on BOTH transports (the only fps lever
  on TCP). Pure `frame_drop_at_floor`; `MACRDP_ADAPTIVE_FLOOR_FPS` tunable. Live log
  confirmed: bitrate AIMD → 750k floor under rising ack-lag → P2b caps to ~10 fps
  (choppy-but-steady, in sync) → recovers to the 6M ceiling + full fps when loss clears.
  Remaining sub-pieces: a **stronger TCP signal** (`TCP_CONNECTION_INFO` RTT+retransmits /
  write-backpressure — less spiky than ack-lag); the CN/RTT/window signals; and tuning the
  control law against a real-Windows-server capture. **Concrete
  manifestation found 2026-06-28:** EGFX-over-UDP reconnect freezes *intermittently*
  because the server never throttles on the client's EGFX `queueDepth` —
  `GfxHandler::on_frame_ack` only records ack timing, so macrdp ships at full rate while
  the client's queue runs away (observed peak ~352k) → frozen display + RDPEUDP ACK
  storm. A focused **queue_depth-aware throttle / frame-drop** (a sub-piece of this item)
  is the targeted fix; note raw `queueDepth` is oddly large even when healthy (~30k–82k),
  so capture a real-Windows-server baseline before picking a threshold. **First sub-piece
  SHIPPED (#89/v0.8.17):** a frame-ack-lag backpressure gate in `submit_bgra` with a
  trickle floor (drop most captures when the client's ack lag is high, but never to zero —
  mstsc needs trailing frames to present/ack) — removes the *load*-induced freeze on a
  clean link; the fuller congestion-responsive controller below remains. Today macrdp ships
  a fixed ~60 fps + a 2 s periodic IDR regardless of the client's congestion signal, so
  under loss the ordered stream HOL-blocks and EGFX **freezes** (finding #3/#4). A real
  Windows server under the same ~8% loss **degrades gracefully** — skips frames / drops
  framerate, never freezes — via **URCP congestion control + encoder-side frame dropping**,
  and *without* FEC (observed 2026-06-28, finding #5). The lever: feed a controller the
  RDPEUDP feedback macrdp **already receives and ignores** → dynamically lower
  VideoToolbox bitrate, skip frames to a lower effective fps, and back off the periodic
  IDR under congestion. Concrete signals already on the wire:
  - `RDPUDP_FLAG_CN` (congestion notification; reply `RDPUDP_FLAG_CWR`) — **the exact
    "CN" mstsc sent in finding #4 before abandoning the tunnel, which we ignored**;
  - loss = gaps in `RDPUDP_ACK_VECTOR_HEADER` (+ retransmit events);
  - RTT / queuing-delay trend from ACK timing (+ RDPEUDP2 ack timestamps / AckOfAcks);
  - flow ceiling = peer's advertised `uReceiveWindowSize`.
  Needs *a* controller on those (delay+loss+CN), **not** a full URCP reimplementation.
  Design shape:
  - **`--bitrate`/`--fps` become the clean-link *ceiling*, not fixed targets** (today
    both are set once at session start). Controller operates in `[floor, ceiling]`; clean
    link = full configured rate (unchanged from today), congestion pulls down, recovery
    climbs back. Needs a **floor** (~0.5–1 Mbps / a few fps) so it degrades to "choppy
    but alive," not dead.
  - **Lever order:** (1) lower bitrate first — `kVTCompressionPropertyKey_AverageBitRate`
    is **live-settable**, no encoder rebuild (softer image, smooth motion); (2) drop
    frames (don't submit captured frames) for lower effective fps when bitrate cuts aren't
    enough — fewer frames + fewer packets, the visible "skipping"; (3) **back off / stretch
    the periodic IDR while congested** (a ~240 KB keyframe is the worst thing to inject —
    it's what wedges macrdp today), force one only on real recovery.
  - **Two feedback adapters, same output.** UDP path reads the RDPEUDP signals above
    (CN / ACK-vector loss / ack-timing RTT). **TCP path can't see per-packet loss** (kernel
    hides it) → read **write backpressure** (SharedWriter blocking / send-buffer full) +
    `TCP_CONNECTION_INFO` (RTT, retransmits via `getsockopt`, macOS). Same controller +
    same VT-bitrate/frame-drop/IDR-backoff levers; only the input source differs per transport.
  Bigger than FEC (dead) or auto-fallback (band-aid). Worth a real-server↔mstsc capture
  first to read the URCP signaling. See finding #5 in `docs/rdp-udp-multitransport-feasibility.md`.
- [ ] **SCReAM-style controller upgrade (replace the AIMD control law)** — scoped
  2026-06-30, the concrete next step of the rate-control item above. Swap the current
  `--adaptive-bitrate` AIMD law for an **open, real-time congestion controller**: SCReAM
  (RFC 8298, self-clocked off acks + one-way-delay + loss — best fit for RDPEUDP feedback)
  or a loss+RTT hybrid (Copa/BBR-lite). **Do NOT implement "URCP" by name** (no public
  reference impl; outside the MS-RDPEUDP2 Open Specifications Promise → patent/licensing
  gray zone) and **do NOT link libwebrtc/GCC** (huge C++ dep; GCC also fits worst — its
  delay controller wants TWCC per-packet arrival timestamps RDPEUDP doesn't natively
  produce). Steps: (1) extract the control law behind the existing controller seam, keeping
  AIMD as an A/B fallback; (2) implement the SCReAM core in Rust (~a few hundred lines):
  target rate / congestion window from OWD trend + loss + `RDPUDP_FLAG_CN`, self-clocked
  off acks; (3) **feed it from the transport-level RDPEUDP datagram acks** (already parsed
  in vendored `ironrdp-rdpeudp`), not today's coarse one-per-frame GFX `FrameAcknowledge`
  lag — TCP path keeps its `TCP_CONNECTION_INFO` / write-backpressure signal; (4) outputs to
  the existing VT levers (live `AverageBitRate`, `frame_drop_at_floor`, IDR backoff — already
  wired); (5) tune + verify on real mstsc under loss, A/B vs AIMD. **Value:** better graceful
  degradation on BOTH the reliable UDP tunnel AND the TCP path. **Caveat (the easy half):**
  this does NOT stop the reliable-ordered-tunnel HOL-block *freeze* — that needs the deferred
  lossy-video substrate (these CCs assume a droppable flow); a better controller on a reliable
  stream still HOL-blocks. So it's a standalone graceful-degradation win, not the freeze cure;
  `UDP_MIGRATE_EGFX=0` + watchdog→TCP stay the robust answer until the substrate exists.
  mstsc-primary for the UDP path (Mac/FreeRDP are TCP-only). See finding #5 (the open-CC
  analysis + signal-mapping table) in `docs/rdp-udp-multitransport-feasibility.md`; refs
  SCReAM RFC 8298, NADA RFC 8698.
- [ ] **A/V desync under packet loss** (user-reported 2026-06-29, after P3). Audio drifts
  from video under drops, most apparent on the TCP path. Root constraint: **RDP has no A/V
  sync primitive** (RDPSND + EGFX are independent channels, no shared clock/PTS) → true
  lip-sync is impossible, only *reduce* drift. The P3 adaptive video catches up (speeds/
  slows) while fixed-rate audio can't, which makes the drift visible. Two partial levers,
  two levers: **A** — EWMA/hysteresis smoothing of the video controller (**DONE
  2026-06-29**, shipped with the rate-control EWMA work above; user confirmed "audio more
  in sync" + less catch-up speed-up); **B** (remaining) — tighten the audio-lag resync
  (vendored `dispatch_audio`, ~300 ms threshold tuned for resize-freezes, not slow drift)
  to keep audio live, at the cost of choppier audio. Lever A substantially improved it;
  B only if the residual drift/skips still bother in daily use. Detail:
  `project_av_sync_under_drops` memory.
- [ ] **EGFX-over-UDP watchdog — ack-lag-pegged secondary trigger** (refinement of the
  shipped watchdog above). The watchdog fires on ~3s of *fully silent* acks; a real wedge
  dribbles a few stray acks before going silent, so it latched at `since_ack_ms≈7.7s` in
  the clumsy soak (vs. 3s ideal). Add a second trigger that fires when the frame-ack *lag*
  (shipped−acked) stays pinned above threshold for N s even if odd acks trickle in, to
  shorten the real-wedge recovery window. Low priority — the freeze already recovers.
- [ ] **UDP multitransport — explicit TCP-close → listener peer-evict signal** (the
  deferred half of M3c; the *correct* fix for dead-peer reclaim). Today the listener only
  reclaims a peer via the activity-based idle-GC, whose timeout had to be raised to 60s
  (2026-06-29) because mstsc goes near-silent on the UDP flow when idle (~15s keepalive)
  and a shorter timeout reaped *live* idle peers → permanent EGFX freeze. With a real
  TCP-session-close signal (server marks the connection's cookie retired in the shared
  `CookieRegistry` → listener drops that peer), a dead peer is reclaimed *immediately* on
  disconnect and the idle-GC can be a long pure backstop (no risk of reaping a live idle
  client regardless of its keepalive interval). Shared-state signal mirrors the existing
  per-cookie tunnel-bound flag. See vendor `listener.rs` `PEER_IDLE_TIMEOUT_MS` + the
  feasibility doc "M3c peer GC".

- [x] **UDP multitransport Phase 2 — lossy `UdpFecL` + DTLS + 1+1 redundancy** (FEC dropped).
  **Lossy AUDIO is DONE + verified.** Phase 1 (reliable EGFX-over-UDP) shipped (v0.8.15,
  clean-link only). Phase 2 loss resilience for *audio* is now shipped and soaked: lossy
  RDPEUDP delivery (deliver-on-arrival, no retransmit) + DTLS-over-lossy + the dual-channel
  topology (MS-RDPEA format handshake on the reliable `AUDIO_PLAYBACK_DVC` over TCP; AAC
  Wave2 data Soft-Synced onto the lossy `AUDIO_PLAYBACK_LOSSY_DVC`) + **1+1 duplicate-send**
  (each datagram sent twice; client DTLS anti-replay dedups → p→p² loss). **Soak-verified on
  real mstsc 2026-06-29:** dup=0 glitches at 5% loss; dup=1 stays smooth at 5/10/15% (trace
  jitter only at 15%). Promoted from the four expert env gates to the single
  **`--enable-lossy-audio`** flag (#101). Back-to-back duplicates were enough — the
  documented staggered-duplicate hardening was NOT needed (deferred unless a future burst
  case defeats 1+1). Remaining Phase-2 piece is *video* over the lossy tunnel (the known
  HOL-block ceiling — separate, lower value); see the lossy-video deferral and the
  watchdog-timeout follow-up above.
- [x] ~~**Reed-Solomon FEC** (RDPEUDP v1 `UDPFECL`)~~ — **CLOSED, structural NO-GO.**
  FEC is a dead/legacy feature across the *whole* RDP ecosystem, not just a macrdp gap
  (2026-06-28 industry survey): the only stack that ever shipped FEC is Microsoft's
  RDP-8.x/RemoteFX-over-UDP server (v1 lossy); **Microsoft removed FEC in RDPEUDP2** and
  modern Windows (RDP 10+, AVD Shortpath) negotiates RDPUDP2 → retransmit-only, **never
  FEC** (confirmed by our own zero-FEC capture). FreeRDP deliberately skipped it
  (RDPUDP2-only). So **no current client would decode macrdp-emitted FEC** — building the
  encoder is pointless. The 1+1 redundancy stand-in (above) is the only loss-resilience
  lever reachable for a modern client. Would only reopen with legacy-Windows-8.x test
  machines, which isn't a realistic target. See the "Industry status" + "P2.3 FEC capture
  RESULT" notes in `docs/rdp-udp-multitransport-feasibility.md` + `vendor/macrdp-rdpeudp/CLAUDE.md`.

- [ ] **Generic USB redirection (MS-RDPEUSB) — FreeRDP: DRIVE MOUNTS ✅✅ (Phase 3.2 bulk). mstsc: ENUMERATES + CONFIGURES + negotiates FORMAT ✅ (2026-07-07); only gap = client doesn't deliver bulk frames (mstsc-side). Remaining: camera-redirection channel, device-class streaming (isoch/interrupt), retract/multi-device.**
  **mstsc now enumerates, configures, and negotiates format end-to-end** (verified camera `09da:2692`
  + audio/HID `0573:1573`; FreeRDP mass storage regression-verified — mounts + read/write). Fixes,
  all FreeRDP-safe: (handshake) per-device channel needs the FULL caps→CHANNEL_CREATED→RIMCALL_RELEASE,
  accept `UsbDevice=0`, route interface-0 completions by function id; (SelectConfiguration) one
  interface-info per interface NUMBER at alt 0 (not per alt-setting → dup interface numbers) + carry
  the FULL config descriptor (`ironrdp-rdpeusb` div 3), was `0x80070057`; (control) map each SETUP to
  the TYPED URB real Windows uses (`CLASS_INTERFACE`/`GET_DESCRIPTOR_FROM_INTERFACE`/…) not the generic
  `CONTROL_TRANSFER_EX` mstsc rejects — 135+ transfers succeed, UVC probe/commit completes; (bulk)
  `USBD_SHORT_TRANSFER_OK`; `RIMCALL_RELEASE` recognized+ignored.
  **Remaining gap (client/mstsc-side, NOT a server bug):** a camera enumerates + negotiates format but
  mstsc never returns bulk video frames — webcams stream over mstsc's **separate "Video capture devices"
  camera-redirection channel** (a different high-level protocol macrdp doesn't implement). True webcam
  support = implement that channel (separate feature). isoch (camera/audio) + interrupt (HID) endpoints
  also unimplemented. mstsc's RemoteFX list EXCLUDES mass storage (rides Drives/RDPDR), so the verified
  bulk path can't be exercised from mstsc. Detail: [[project_usb_redirection_feasibility]].
  Path: user-space virtual USB host controller via `IOUSBHostControllerInterface` (a **public,
  headered** IOUSBHost.framework API — NOT private SPI as first assumed; its doc says it
  "create[s] synthetic USB devices"). Entitlement `com.apple.developer.usb.host-controller-
  interface` **GRANTED** to QGLA89KHM7 (FB23363880). All on branch `feat/usb-redirect-spike`.
  - **Phase 1 GO** (2026-07-01, `--usb-spike`): entitled signed+provisioned build creates the
    controller and the kernel begins the command exchange → the route works.
  - **Phase 2 GO** (2026-07-06, commit `ab91a63`): `usb_spike.m` drives the full UserHCI
    command/doorbell loop and a **hardcoded synthetic device enumerates LIVE in `ioreg`**
    (VID 0x1209/PID 0x0001, full EP0 GET_DESCRIPTOR flow, clean teardown) — the whole macOS
    presenting path proven.
  - **Phase 3.0 GO** (2026-07-06, commit `3a435c9`): URBDRC server-direction DVC observe-only
    spike GREEN — `--enable-usb-redirection` advertises URBDRC + runs the MS-RDPEUSB capability
    exchange; **verified locally with a plain `cargo build`** (observe-only never touches the
    UserHCI controller, so no entitled build needed) via `sdl-freerdp /usb:auto` → channel
    opens (Create status 0) + caps exchange completes (S_OK). No `AddDevice` only because this
    Mac has no attachable USB device to redirect. Vendored ironrdp-server **divergence 16**
    (`src/rdpeusb.rs`, `UrbdrcServer` + `UrbdrcServerFactory`); `ironrdp-rdpeusb` added as a
    git dep (PDU-only, pinned rev).
  - **Phase 3.1a GO** (2026-07-06, commit `38a360f`): the server opens a **per-device DVC** on
    the client's `ADD_VIRTUAL_CHANNEL` (via `ServerEvent::Urbdrc(OpenDeviceChannel)` → the
    `client_loop` dispatch arm → `DrdynvcServer::create_channel(UrbdrcDeviceProcessor)`), which
    sends `RIMCALL_RELEASE` on the new channel so the client sends `ADD_DEVICE` with the real
    descriptors. **Verified live** with a USB-3 flash drive (full handshake → per-device channel
    → `ADD_DEVICE` = GO, session stays up). Both `process()` impls now **tolerate decode errors**
    (never tear down the session) — the pinned `ironrdp-rdpeusb` `SupportedUsbVer` enum stops at
    USB 2.0 and rejects the SSD's USB-3.2 `0x320` caps; adversarially code-reviewed clean.
  - **Phase 3.1b(1) GO** (2026-07-06, commit `357624f`): the client's `ADD_DEVICE` now **fully
    parses** (real descriptors, `usb_version=Usb32`), not just header-recognized. **Vendored
    `ironrdp-rdpeusb`** (leaf crate → clean one-sided path-dep; `ironrdp-str` pinned via
    `[patch.crates-io]`) with a **lenient `UsbDeviceCaps` decode**: `SupportedUsbVer`/`UsbdiVer`/
    `UsbBusIfaceVer`/`DeviceSpeed` are data-carrying enums with the named values + an `Other(u32)`
    fallback (named `Usb30/31/32` added), so a modern USB-3 device's `0x320` caps parse instead of
    erroring. Verified live with a USB-3.2 flash drive. New vendored crate divergence. **NOTE: the
    upstream form (#1418) was reshaped to newtype-over-`u32` + consts at CBenoit's request — so at
    pin-bump this vendored `Other(u32)` shape is REPLACED and call sites shift
    `SupportedUsbVer::Usb32`→`::USB_32`; see the Upstreaming-watch #1418 entry.**
  - **Phase 3.1b(2a) GO** (2026-07-06, commit `5ef8e4b`): a server-initiated **`GET_DESCRIPTOR`
    control transfer round-trips REAL device data** — proven observe-only (plain `cargo build`).
    On `ADD_DEVICE` the device processor reactively sends `RegisterRequestCallback` +
    `TransferInRequest(GetDescriptorFromDevice)` and decodes the `URB_COMPLETION`. Verified live:
    `hresult=0x0 descriptor_len=18 vid=0x2174 pid=0x2100` — the flash drive's real VID/PID read
    from the physical device. macOS libusb kernel-detach was not a blocker after unmount. This
    de-risks the whole transfer path.
  - **Phase 3.1b(2b) part 1 GO** (2026-07-06, commit `e79fa85`): the transfer path is now a
    reusable **async `UsbHandle`/`UsbRouter`** seam (the RdpdrHandle pattern: 31-bit req-id router +
    `ServerEvent::Urbdrc(SendMessages)` DVC-framed dispatch + `DeviceDescriptor::parse`), and
    `UrbdrcDeviceProcessor::process()` shrank to decode-and-route. The descriptor fetch is driven
    through the handle. Verified live: `vid=0x2174 pid=0x2100 usb_version=0x0320`. (Elegance
    refactor of the 2a spike.)
  - **Phase 3.1b(2b) part 2-i GO** (2026-07-06, commit `c464df0`): **device-callback seam** — the
    vendored server exposes the `UsbHandle` via `UrbdrcServerFactory::device_callback()`; the
    per-device processor invokes it on `ADD_DEVICE`, and the transfer **driver moved into macrdp**
    (`src/usb_redirect/mod.rs::drive_device`). `UrbdrcDeviceProcessor::process()` is now purely
    decode-and-route. Verified live: macrdp's driver fetched `vid=0x2174 pid=0x2100`. (Elegance +
    the exact hook the UserHCI integration needs.)
  - **Phase 3.1b(2b) part 2-ii GO ✅✅ — the Phase-3.1 milestone: a REAL client device enumerates
    locally** (2026-07-06, commits `c1f27e9` async boundary + `0ffc6ce` presenting side). 2-ii-a
    restructured `usb_spike.m` to async out-of-band EP0 completion (raise via C callback → leave
    outstanding → `macrdp_usb_complete_control_in` `dispatch_async`es onto `self.interface.queue`),
    with a bidirectional C ABI; `--usb-spike` still enumerates the synthetic device through it.
    2-ii-b wired `imp::present_device`: create the controller with a Rust control-IN callback that
    services each EP0 `GET_DESCRIPTOR` by awaiting `handle.get_descriptor()` (client-sourced over
    URBDRC). **Verified entitled + FreeRDP `/usb` (flash drive): ESD310C, idVendor=0x2174 enumerates
    on macrdp's UserHCI controller** (ioreg `@80100000`), device + string descriptors (product
    "ESD310C") sourced live from the client. Non-entitled path degrades gracefully.
  - **Phase 3.2 STARTED — teardown/lifecycle first** (2026-07-06, commit `3c85845`): the UserHCI
    controller is now destroyed on disconnect instead of leaking until process exit.
    `UrbdrcDeviceProcessor` holds a `watch::Sender`; each `UsbHandle` carries a subscriber +
    `closed()`; the server's `static_channels` reset (`server.rs:1244`) drops the processor on
    disconnect → `closed()` resolves → `present_device` breaks + destroys the controller. Verified
    entitled + FreeRDP: the presented ESD310C disappears from `ioreg` on disconnect (server stays up).
  - **Phase 3.2 bulk — SelectConfiguration done + a test-environment blocker found** (2026-07-06,
    commit `ed735d5`): implemented the config-descriptor parse + `SelectConfiguration` URB (opens the
    device's pipe handles — the prerequisite for bulk). **The URB is verified correct** (FreeRDP
    parses + attempts it), **but the macOS-client loopback CANNOT complete bulk**: FreeRDP's libusb
    can't detach the mass-storage kernel driver to claim the interface (`LIBUSB_ERROR_ACCESS`), which
    every bulk transfer needs. EP0 descriptor reads work; bulk needs a **claimable-interface client**
    (a real Windows client, or a **Linux FreeRDP** client where kernel-detach works — i.e. a second
    machine). Degrades to enumerate-only (5s timeout).
  - **Phase 3.2 dedup — done, then hardened** (2026-07-06, commits `e11eed3` then the bulk commit):
    one presenting controller per physical device. Initially keyed on the client's
    `device_instance_id`, but that FAILED live — FreeRDP announces one drive twice with instance ids
    differing by a byte (`…d31`/`…d32`), so both presented and the two virtual drives **dueled over
    the single client device** (10 s SCSI timeouts, failed mount). Re-keyed on the device's **stable
    hardware identity** (`VID:PID:bcdDevice`, fetched before claiming). Unit-tested; verified live
    (one controller, clean mount). (`UsbHandle` still exposes `device_instance_id` for logging.)
  - **Phase 3.2 bulk IN/OUT forwarding GO ✅✅ — the redirected DRIVE MOUNTS** (2026-07-06): 
    `UsbHandle::bulk_transfer_in/out` (`TsUrb::BulkInterruptTransfer` on the SelectConfiguration pipe
    handles, direction-flag matched) + the Obj-C ring walk generalized to the bulk endpoints (async
    out-of-band completion, same pattern as EP0 control-IN). **Verified end-to-end on a real Linux
    FreeRDP client** (UTM-QEMU Ubuntu 24.04 ARM64 + a **USB-2.0 hub** to force high-speed so the
    USB-3.2 SSD enumerates in QEMU; guest `udev MODE=0666` + `xfreerdp /usb:dbg,id:2174:2100`): the
    ESD310C **mounts on the Mac and stays mounted**, 1300+ steady bulk transfers, no resets/timeouts.
    Two load-bearing fixes: (1) the hardware-identity dedup above; (2) an Obj-C **endpoint-object
    identity guard** on completion — a device reset destroys+recreates the endpoint at the same key
    (new Active object, but `p.msg` points into the old freed ring), so the completion is dropped
    unless `endpoints[key]` is still the same object it was raised on (fixes a reset-during-bulk
    SIGSEGV the liveness check alone missed).
  - **Phase 3.2 control-OUT forwarding — done** (2026-07-06): EP0 host→device requests the local
    kernel issues (mass-storage Bulk-Only Reset `bReq=0xff` / Clear-Feature(HALT)) now forward to the
    real device via `UsbHandle::control_transfer_out` (generic `URB_FUNCTION_CONTROL_TRANSFER_EX`,
    pipe 0 = default control EP); the standard requests the host controller / SelectConfiguration own
    (SET_ADDRESS/CONFIGURATION/INTERFACE) stay a local ACK. Obj-C forwards on the control STATUS stage
    (no-data requests are SETUP→STATUS) and stashes any DATA-OUT payload. **Regression-verified live**
    (clean mount + file copy + remove/reattach unaffected; the one SET_CONFIGURATION seen was correctly
    NOT forwarded). The forward path itself only fires under a SCSI error/stall, which didn't occur, so
    it's implemented + regression-safe but not yet observed firing.
  - **Phase 3.2 remaining** (generic control-IN forwarding is DONE — the 2026-07-07 hardening pass
    added `UsbHandle::control_transfer_in`; Get Max LUN verified forwarded+answered live). Left:
    **(a)** explicit `RETRACT_DEVICE` PDU — SMALL but low value, the client channel-close path already
    covers detach/reset live-verified; **(b)** true multi-device — MEDIUM, needs the iSerialNumber
    string descriptor to distinguish identical models + two identical devices to test; **(c)**
    dispatch-priority tier. Test rig proven: UTM-QEMU Linux FreeRDP + USB-2.0 hub. Plan:
    `~/.claude/plans/wobbly-honking-minsky.md` §3.2.
  - **Phase 3.3 ISOCHRONOUS transfer spike — M0 (observe-only) LANDED, live go/no-go DEFERRED**
    (2026-07-10, user away from the USB rig). Isoch is the last missing transfer type
    (control/bulk/interrupt all work); it blocks isoch webcams + **USB audio** (mic/speaker).
    Staged M0 (observe) → M1 (forward isoch-IN), **IN-only**, a USB **mic** as the lowest-bandwidth
    go/no-go device. **Key finding: the vendored `ironrdp-rdpeusb` PDU layer is already isoch-ready**
    (`UrbFunction::IsochTransfer`(10) + `TsUrb::IsochTransfer` encode/decode/size; rides the existing
    TransferIn/Out envelope; `UrbCompletion::decode` auto-synthesizes the per-packet IN result) —
    **NO ironrdp-rdpeusb change needed for an IN spike.** **M0 code is written + compiles
    warning-free + an entitled `.app` is built/installed to `/Applications`** (uncommitted
    working-tree changes on `main`, ALL in `src/usb_redirect/usb_spike.m` only; default path
    byte-identical since USB redir is opt-in): (1) `macrdp_ep_transfer_type()` reads the
    EndpointCreate descriptor ptr (`data1`) → `bmAttributes&0x03`; create log tags `(ISOCHRONOUS)`.
    (2) `walkEndpoint:` catches `IOUSBHostCIMessageTypeIsochronousTransfer` (0x3b) before the
    default "unexpected type" path. (3) `observeIsochTransfer:` logs each TRB's frame#/ASAP/len/buf
    + inter-TRB **gap (ms)** for cadence and completes it **zero-length success** (NOT forwarded);
    throttled first-32-then-every-256th; counters cleaned on EndpointDestroy.
    **PENDING LIVE TEST:** `launchctl bootout gui/$(id -u)/com.clintcan.macrdp`, run foreground
    `/Applications/macrdp.app/Contents/MacOS/macrdp --keychain --enable-usb-redirection 2>&1 |
    grep -E 'usb2|ISOCH'`, FreeRDP `/usb:id,<vid>:<pid>` a mic (release the client's own audio
    driver first), open **Audio MIDI Setup**/QuickTime to open the isoch EP. **GREEN** = steady
    `ISOCH observe … gap≈1.000ms` lines → build **M1** (mirror the bulk path across all 3 layers:
    `isoch_transfer_in` UsbHandle method + `TransferReq::Isoch` arm + isoch endpoint classification
    out of `interrupt_eps`; expect to need DEPTH like the bulk read-ahead engine). **RED** = no
    lines / immediate teardown / sub-ms bursts we can't meet over the network → document the ceiling
    and stop (like the UDP client-support finding). Core risk M0 answers: can isoch meet macOS's
    timing over a network redirect (no retransmit + tight service intervals) at all. OUT/speakers
    would need the full `UsbdIsoPacketDesc` back (out of scope; IN-only). Plan:
    `~/.claude/plans/wobbly-honking-minsky.md`.
  Gates to the official signed+provisioned build for the *presenting* side (entitlement baked
  into the signature). See `docs/usb-redirection-feasibility.md` +
  [[project_usb_redirection_feasibility]].

- [ ] **#321 (rophy): French/British KLID → the Windows `-PC` layouts. Test a Mac client before
  merging.** Set a French input source on the MacBook Air, connect with Windows App to a test copy of
  #321, and type rophy's table (6, 8, minus, AltGr+E/0/3): what KLID does Windows App for macOS announce,
  and do the keys type Mac or Windows French? If Mac clients send 0x040C and expect Mac positions, keep
  the Mac layout when the client fingerprint says macOS. Review posted 2026-11-27; not in v0.12.0.

- [ ] **Multi-monitor (client-side multi-display), experimental.** Phase 1 shipped in v0.11.0; live
  layout changes work on mstsc and Windows App on Windows (2026-11-25, branch
  `feat/multi-monitor-live-layout` + fork branch `macrdp-mm-live-layout`). Next: a faster re-layout
  (keep unchanged captures, `update_configuration` for the rest); adding or removing a monitor
  mid-session; the headless modes; windows spread across monitors (window-follow and Ctrl+Alt+G use the
  primary only); Windows App for macOS. Notes: `docs/multi-monitor-design.md`, "Live layout changes".

- [ ] **Production-readiness roadmap** (scoped 2026-06-29, in progress). What would lift
  macrdp from "polished v0 daily-driver for trusted LANs" to "reliable, secure, unattended
  single-session server for a LAN/VPN." Full prioritized plan in
  `docs/production-readiness-roadmap.md`. Recommended starting trio status: (1) real
  operator-supplied TLS certs (`--cert`/`--key`) **DONE 2026-06-30 #104**; (2) auth
  rate-limit + lockout + audit log (`src/auth_guard.rs`) **DONE 2026-06-30 #105**; (3) a
  48–72 h **soak to shake out leaks/drift — IN FLIGHT (Tier 2.4, running 2026-07-01; see
  the In flight section above + `scripts/soak-monitor.sh`)**. Also done:
  log rotation + startup reaper (Tier 2.5, #103) and the **hung-but-alive health-check
  watchdog (`src/health.rs`) — DONE 2026-07-03** (probes the tokio runtime from a
  dedicated OS thread; exits code 70 on a sustained wedge → launchd restarts;
  on by default when headless, env-tunable). **Tier 2.5 now complete.** Tier 2.6
  (per-connection worker processes) — **the `--fork-workers` model was REMOVED
  2026-07-17**: the reconnect-blank now self-heals in place via core reactivation
  (v0.8.27), so its reconnect-freshness rationale was moot and single-process is the
  only model. Still open beyond the soak: Tier 3 polish. Hard
  ceiling (NO-GO): multi-user concurrent GUI sessions (macOS limit).

## Parked — scoped, low priority

- [ ] **Lossy audio + `--udp-migrate-egfx` on UDP together.** **Built: clintcan/IronRDP#4** (2026-11-24); see the
  in-flight list. Left out on purpose: the tunnel's inbound data after an in-place reactivation (design point 8). Today a connection gets one Soft-Sync, and
  lossy audio takes it, so video stays on TCP. Fix: offer a reliable and a lossy tunnel, then one Soft-Sync
  with two channel lists. The 2026-11-16 spike showed mstsc opens both tunnels (local stash `spike: second
  reliable UDP offer`). The listener already keys peers by address; the work is per-tunnel state in
  `mt/session.rs`, a list-taking `request_soft_sync` in the dvc fork, and per-tunnel recovery. Disconnect must
  retire both tunnels' bound flags, or the listener reads the idle one as dead. Low value on a LAN, where
  video over UDP gains little over TCP.

- [ ] **#168 — `--detach-primary` panel-re-enable ROOT FIX (macOS 26.x).** The stopgap (#169,
  above) restarts the process so the CGS disable reverts, but the real fix — re-enabling the
  panel *in-process* — is not achievable via display-config transactions on 26.5 (@antonmos
  tried 5 tx structures; only process exit reverts the app-scoped disable). Issue #168 stays
  **open**. No known in-process path today; revisit if a future macOS restores it or a new
  CGS/SkyLight lever surfaces. `--shield-primary` sidesteps it entirely (no disable), so it may
  simply be the long-term headless direction on 26.x+ rather than something to fix in detach.

- [ ] **#167 — Dock invisible over RDP when a detach/capture vd is re-moded SMALLER than the
  still-online physical panel.** The Dock strip sizes to the largest *online* display, so a vd
  smaller than the (online-but-blanked) physical puts the Dock off the captured region. Repro'd
  on bare `main` — PRE-EXISTING (via #155 live-resize), not a regression. Fix = `ConfigureForSession`
  on the detach/capture disable tx, but that trades away crash-safety auto-revert → parked behind
  a future opt-in **`--persist-detach`**. Documented in `docs/known-quirks.md`, not shippable as-is.

- [ ] **Crash-report watch (post NSPasteboard-mutex fix).** The rare churn-time
  NSPasteboard use-after-free SIGSEGV was fixed 2026-07-07 via a process-global
  pasteboard mutex (`clipboard::pasteboard_guard()`, released in v0.8.29) — but it was
  rare, so it's unproven-by-repro. Keep the `.ips` files and watch new crash reports for
  a DIFFERENT signature. The 2026-06-28 `UNKNOWN_0x32` pthread crash is a separate,
  still-open one-off.

- [x] **Auto-sized virtual display — SUPERSEDED/ANSWERED by #155 + v0.8.39.** The open
  question ("does `CGVirtualDisplay applySettings` live-resize cleanly or need recreate?") is
  answered: **it live-resizes cleanly** (`VirtualDisplay::resize` re-applies a single mode via
  the shared `apply_single_mode`; the descriptor's 8192×8192 max is a lifetime cap). The
  feature itself shipped as live client-driven resize (MS-RDPEDISP, #155/v0.8.37, antonmos) —
  the vdisplay re-modes to the client's requested size on connect AND on every window
  drag/maximize — then v0.8.39 (#160 + #162) made it smooth on the headless path (see below).

- [x] **Smooth-resize on the headless path — DONE v0.8.39 (#160 + #162, closes #161,
  2026-07-18).** A live resize needs a core reactivation, which on
  `--capture-primary`/`--detach-primary` cascaded into a visible session re-cycle (gamma
  flicker + audio restart) and stranded windows/Dock. Fixes: **(1)** the overlay watcher polls
  through the reactivation's transient 1→0→1 session flap (2.5 s grace; the gap is variable
  ~0.5–0.9 s — a fixed sleep was proven insufficient) instead of tearing down the headless
  capture (#160); **(2) ROOT CAUSE of the Dock/window churn:** the vd's `(0,0)`/main
  placement was `ConfigureForAppOnly` — process-scoped, never persisted — so **every
  `applySettings` re-mode re-derived the arrangement from the WindowServer's session store**
  ("physical is main") and snapped the vd off `(0,0)`: Dock jumped to the blanked panel, and
  a variable-timing relayout kept re-stranding windows AFTER the post-resize gather placed
  them (both sweeps at +0.7 s/+1.7 s re-finding all 8 — sweep-retry is whack-a-mole, don't
  extend it). Fixed with **`ConfigureForSession`** (the store agrees → nothing to snap back
  to); crash-safety unchanged. Defense-in-depth kept: a **synchronous** `reanchor_as_main`
  after each re-mode (off-thread is too late — the Dock has already settled and won't
  re-follow) + a two-sweep post-resize auto-gather (#162). Live-verified consistent across
  maximize + drag-between-monitors on real mstsc. Full lesson: the vd-arrangement quirk note
  in `docs/known-quirks.md`. `DetachedPrimary` keeps `ForAppOnly` deliberately (its disable
  tx must auto-revert on SIGKILL); revisit only with live evidence of the same bug on detach.

- [ ] **`cycle_apps` lock nesting (`CYCLE_SESSION` → `mru`).** Currently safe by consistent
  acquire order; de-nest as a follow-up to the PR #84 hardening if revisiting that area.

- [x] **On-demand A/V resync hotkey (`Ctrl+Alt+Shift+R`) — DONE v0.8.38 (#159, 2026-07-17).**
  Manual recovery of a session gone stale after a long idle — a blanked screen and/or drifted
  audio (mstsc; the audiodg drift is client-side and un-observable from the server, so
  auto-detection is a dead end — this is a lever the user presses when they *see* it). Video
  forces a clean IDR keyframe (`Gfx::force_keyframe`, repaint the stale presentation); audio
  rebuilds its SCK stream via the existing self-heal `'reconnect` (a brief gap drains the
  client's backlog + re-baselines timing, like a minimize→unminimize). No disconnect;
  always-on like `Ctrl+Alt+G`; Win-key-free so mstsc forwards it. **Load-bearing: video uses a
  forced IDR, NOT the core reactivation** — the reactivation un-blanks too but on the
  `--virtual-display`/`--capture-primary` headless path cascades into a visible ~1–2 s session
  re-cycle (vd re-mod → #155 live-resize surface reset → SessionTracker teardown + headless
  re-capture); the IDR is flicker-free. `Gfx::request_reactivation` kept `#[allow(dead_code)]`
  as the escalation for a surface-retention blank an IDR can't clear. Live-verified on real
  mstsc (un-blanked smoothly, audio resynced, zero flicker). See the quirk note in
  `docs/known-quirks.md`.

- [ ] **Auto-mute on silence (audio-only).** Long-idle YouTube unpause loses audio
  (Windows audiodg suspends after hours of digital silence). Must be audio-only (not the
  shared `display_suppressed` gate, which would freeze the desktop). Note: the
  `Ctrl+Alt+Shift+R` resync hotkey (above, DONE) is the *manual* answer to this idle-audio
  drift; an *automatic* audio-only mute-on-silence is the still-parked hands-free version.

- [ ] **AVC444 (4:4:4 chroma).** YUV-pack module + bench scaffold landed; `--avc444` not
  wired. VT hw-encoder serializes → 1080p-comfortable, 4K doesn't fit. Resume only if
  colored-text quality becomes a pain.

## Not planned

- **Printer redirection (RDPDR printer device).** Not implemented; no current demand.

## Upstreaming watch (no action unless a release lands)

- **▶ UPDATE 2026-12-03 — supersedes the 2026-09-16 note below.** Four divergences are merged upstream
  and drop at the next fork rebase (22 → 18): (30) #2465 (glamberson, 41e777e4), (37) #2535 (13a0ffaf),
  (18) #2577 (5d523a31, closes #1484), (14) #2590 (173761a4, `GraphicsPipelineHandler::accept_capabilities`).
  At the rebase: (14) needs `h264.rs` to return `client_supports_avc` from the new hook and the bridge flag
  removed, then a live check (Windows App for Android, or FreeRDP `/gfx:progressive`; Android re-verified
  on the current build 2026-12-03); (30) check that upstream also skips the credential validator after a
  failed cookie. Upstream's "Pull request automation" fails on every PR since 2026-12-03 00:02 UTC because
  GitHub now blocks `pull_request_target` on public repos by default (a Devolutions setting; CI and the
  bot review still run). Remaining candidates ranked in the `project_upstream_ironrdp_open_prs` memory.

- **▶ UPDATE 2026-09-16 — supersedes the "ZERO open clintcan PRs" note below.** clintcan has 0 open
  upstream PRs and 2 open issues (#1484, #1969). Detail: the `project_upstream_ironrdp_open_prs` memory
  and the divergence notes in `docs/ironrdp-divergences.md`.
  - **Divergence (23), second-client preemption, is upstream — with traps.** #1476 MERGED 2026-09-08;
    #1913 MERGED 2026-09-11 replaced its bool with `ConnectionPolicy { Queue (default), Reject, Preempt }`
    via `with_connection_policy`. The bump must add `.with_connection_policy(ConnectionPolicy::Preempt)`
    or takeover silently reverts to the pre-#174 hang. Not drop-in: upstream also invalidates the ARC
    cookie on eviction, and has the #1969 bug. #1483 CLOSED 2026-09-15 as resolved by #1476 + #1913.
  - **#1969** (filed 2026-09-16, reproduced + confirmed causal): under `ConnectionPolicy::Preempt`,
    `on_connection_info` never reaches the handler, because `run()` takes the handler out for the race.
    **FIXED upstream 2026-10-01 by antonmos's #2065** (merged by CBenoit; the handler is now shared via
    `Rc<RefCell<…>>` instead of taken; your three repro tests ship with it). So (22)/(23) can de-vendor with
    `.with_connection_policy(ConnectionPolicy::Preempt)`, and (18) is unblocked. #1934 (preemption as the
    default under Hybrid) is still open — #2065 was its prerequisite. Repro test is committed locally on
    the IronRDP clone branch `repro/preempt-drops-handler-hooks` (not pushed).
  - **Divergence (18), `on_authenticated`, → #1484.** glamberson green-lit filing the patch 2026-09-05 (a
    peer, not a maintainer). The held patch is 392 commits stale and conflicts; it was blocked on #1969, which is **now fixed (#2065,
    2026-10-01)** — so it can be rebased and filed.
  - **Overlapping upstream work to evaluate at the next bump:** divergence (12) multitransport ↔
    glamberson's stack #1951 → #1953 → #1954, **all merged (#1954 on 2026-09-30)** (reliable-UDP EGFX only — no
    lossy audio, no mid-session de-migration); the mic divergence (25) ↔ the `ironrdp-rdpeai` crate on master
    (#1645, 2026-08-12) plus #1946's `ironrdp-server` integration (merged 2026-09-22).
  - Merged since the previous update: #1556, #1690, #1417, #1711, #1769, #1691.

- IronRDP forks are effectively permanent (each carries un-upstreamed divergences:
  multitransport, rdpdr server-direction, smartcard, acceptor KLID+MT, audio-lag/resize/dispatch,
  server ARC auto-reconnect cookie). **#1359 (rdpsnd) + #1397 (acceptor keyboard-layout on
  `AcceptorResult`) MERGED 2026-07-01; #1373 (acceptor honor-size) MERGED 2026-07-02 (`d471bd06`).**
  **MERGE WAVE 2026-07-30/31 (mamoreau + CBenoit): #1453 + #1405 + #1418 + #1420 all MERGED
  (the rebase unblocked #1420). Now ONLY ONE PR open — #1404 (idle since 07-02, now
  CONFLICTING after the master advance) — plus tracking issue #1508. Reactive-only:**
  **▶ UPDATE 2026-08-02: #1404 MERGED (mamoreau) + #1508 CLOSED as completed (done via #1509, MERGED
  08-02) → ZERO open clintcan PRs. Everything below is now merged; kept as the record.**
  - [x] **#1404** `feat(acceptor)!: clamp honored client desktop size to an operator maximum` (**MERGED 2026-08-02, mamoreau**) — the
    honor-size resource-hardening CBenoit green-lit in his #1373 approval. Replaces the `bool` with
    `Option<DesktopSize>` = operator max; client request clamped per-dimension. Upstreams the
    hardened form of acceptor divergence (1).
  - [x] **#1405** `feat(server): send the Server Auto-Reconnect Cookie during logon` — upstreams
    vendored `ironrdp-server` divergence (13). Additive (default `None`): optional ARC_SC cookie
    (MS-RDPBCGR 2.2.4.2) sent as a Save Session Info PDU once per connection, so a client
    auto-reconnects on an ungraceful drop (mstsc won't without it). API mirrors `credential_validator`
    (builder `with_auto_reconnect_cookie` + setter). **MERGED 2026-07-31 (mamoreau).** The phased
    split was accepted — send-side merged; returning-cookie validation + rotation DEFERRED to
    tracking issue **#1508**. (A doc-push exposed a stale-base build break — #1348 removed
    `encode_share_data_pdu` — fixed by rebase + reintroducing the helper as the PR's own; CI green
    before merge.)
  - [x] **#1418** `feat(rdpeusb)!: tolerate unrecognized device-reported USB capability values` —
    opened 2026-07-08, **MERGED 2026-07-31 (CBenoit "LGTM!").** Upstreams vendored `ironrdp-rdpeusb`
    divergence (1) (the lenient USB-caps decode): fixes a real USB-3.2 device (SupportedUsbVersion
    `0x320`) tearing down the URBDRC channel on decode. **REVIEW ADDRESSED 2026-07-10 (commit `80c7c8b9`):** CBenoit REQUIRED
    dropping the `Other(u32)` fallback (it can alias a named value → breaks round-trip/Eq, a pattern
    they're purging codebase-wide), so the 4 device-reported fields are now **newtype structs over
    `u32` with named associated consts** (the `http::StatusCode` shape; matches the crate's own
    `UrbFunction`) — one representation per wire value, no aliasing. Added his requested
    decode-from-raw-bytes test + rstest round-trip. **Double-checked 2026-07-10: build + `clippy -D`
    + tests + fmt all clean, no external consumers.** **2026-07-15: uchouT (community) CHANGES_REQUESTED
    a `check_device_speed` edge — the constraint compared `== HIGH_SPEED` but per MS-RDPEUSB 2.2.11
    `DeviceIsHighSpeed` MUST be 0 at bus-iface-version 0, so a lenient newtype could wrongly accept a
    non-`0x1` non-zero speed. FIXED 2026-07-16 (`04c76e7a`): compare `!= FULL_SPEED` (any non-zero) +
    a 4-case raw-decode rstest. 2026-07-17: uchouT ENDORSED merge (pinged CBenoit "can we just merge
    this?") — community review done, awaiting only CBenoit's merge click. Do NOT double-nudge.**
    Scoped to (1) only —
    rdpeusb (2) `UsbDevice=0` is now its own PR (**#1513**, below). On merge+release, most of rdpeusb
    divergence (1) drops. **Pin-bump churn: macrdp-side call sites shift `SupportedUsbVer::Usb32`→`::USB_32`
    consts (mechanical, only at bump).**
  - [x] **#1420** `feat(rdpeusb)!: carry the full configuration descriptor in UsbConfigDesc` —
    FILED 2026-07-09 (was the drafted rdpeusb div (3)). `UsbConfigDesc` gains `trailing: Vec<u8>`
    (bytes 9..wTotalLength) so `TS_URB_SELECT_CONFIGURATION` carries the full configuration
    descriptor (real Windows rejects header-only with `0x80070057`). **REVIEW ADDRESSED 2026-07-10
    (commit `2cde264f`):** added Copilot's asked-for encode-time validation — `bLength`==9-byte
    header AND `wTotalLength`==header+trailing, so a caller can't emit a descriptor whose
    `wTotalLength` disagrees with the payload (+ `inconsistent_header_fails_to_encode` test).
    **CBenoit APPROVED 2026-07-31 ("LGTM and approving; just needs a rebase").** It was stacked on
    #1418; when that merged first #1420 went CONFLICTING → **REBASED** (`git rebase --onto
    upstream/master` dropped the two now-merged #1418 commits, replayed only #1420's own; `mod.rs`
    auto-resolved), force-pushed → **MERGED 2026-07-31 (mamoreau).** The rdpeusb pair (div 1 #1418 +
    div 3 #1420) is now fully upstream.
    (Local clippy false-alarm during verify: `unfulfilled_lint_expectations` in `ironrdp-str` — a
    crate #1420 doesn't touch — from local rustc 1.97 vs CI's pinned 1.89; reproduces on pristine
    master, CI unaffected.)
  - [ ] **#1513** `fix(rdpeusb): accept UsbDevice == 0 in AddDevice` — OPENED 2026-08-02
    (branch `clintcan:fix/rdpeusb-usb-device-zero`, MERGEABLE, CI green). Upstreams the LAST rdpeusb
    holdout, divergence (2): real mstsc sends `UsbDevice == 0` but #1321's `0x0..=0x3 => Err`
    special-case rejects it → every mstsc ADD_DEVICE fails to parse (FreeRDP uses >=0x4 so it hid).
    **The elegant fix is a NET REMOVAL:** `InterfaceId::try_from` already enforces the valid range
    (`<= 0x3FFF_FFFF`, includes 0; rejects the mask range), so the whole match collapses to
    `let usb_device = InterfaceId::try_from(src.read_u32())?;` — simpler than upstream AND than
    macrdp's own vendored 2-arm match (adopt the upstream one-liner on the pin bump). NOT breaking
    (decoder accepts a previously-rejected value). Test `add_device_accepts_usb_device_zero`; 48
    rdpeusb tests pass. **With #1418+#1420 merged + div (4) drop-on-bump, #1513 merging makes the
    ENTIRE `vendor/ironrdp-rdpeusb` fork de-vendorable at the next pin bump (first whole fork to go).**
  - [x] **#1453** `feat(acceptor): expose client multitransport flags on AcceptorResult` — opened
    2026-07-17, **MERGED 2026-07-30 (mamoreau).** Upstreams the READ-side of vendored `ironrdp-acceptor` divergence (3): surfaces
    `pub multitransport_flags: gcc::MultiTransportFlags` (the client's GCC `MultiTransportChannelData`,
    MS-RDPBCGR §2.2.1.3.8, which the acceptor already parses then discards) so a UDP-capable server
    can decide whether to send a Server Initiate Multitransport Request. **Purely additive, zero
    behavior change** — a line-for-line twin of the merged `keyboard_layout` (#1397) / desktop-size
    (#1373) surfacing at all six touch points. No test (matches #1397/#1373 precedent; acceptor lib is
    `test=false`). clippy/fmt clean. The bulky M3c advertise/emit/offer HALF of divergence (3) stays
    vendored as macrdp UDP policy, so even merged+released this does NOT de-vendor the acceptor.
  Nothing whole-vendor-dir is currently de-vendorable (each fork keeps ≥1 macrdp-specific
  server-direction divergence). **Divergence logs reconciled vs upstream/master 2026-07-08**
  (de-drift committed `27c5a84`): six divergences are already merged upstream and become deletions
  on the next pin bump — dvc (2) close-hook (#1302), acceptor (1)/(2) + server (9)
  honor-size/keyboard-layout (#1373/#1397), server SuppressOutput (#1319), NSCodec (#1332), QOI
  (#1335/#1341). Full ranked list: `project_upstream_ironrdp_open_prs` memory.
  **Pin-bump follow-ups (when the git pin bumps past the merges):**
  (a) past `2d3bdef` → `src/audio.rs` adopts the new rdpsnd handler API (`choose_format` + fallible
  `start(&NegotiatedFormat)`), dropping the hand-rolled `wFormatNo` index logic; (b) past `d471bd06`
  → `main.rs` switches `set_honor_client_desktop_size(bool)` to the builder `with_honor_client_desktop_size`
  (and, once #1404 lands, re-route the shipped `--max-client-size` clamp — currently a local acceptor/server divergence extension, 2026-07-09 — through the upstream `Option<DesktopSize>` honor-size API).
- [x] **DONE — the e258f6a0 bump shipped in v0.10.0 (#194); history below.** **PIN BUMP a5d1c682 → e258f6a0 — DRY RUN DONE 2026-10-01** (branch `chore/pin-bump-e258f6a0`;
  391 upstream commits; **no crate version changed**, so only the git revs move).
  - **3-way merge (old base / our fork / new upstream), conflict hunks:** server **83** (`server.rs` 58,
    `builder.rs` 14, `lib.rs` 4, `Cargo.toml` 4), rdpdr **39** (`esc/mod.rs` 20 = our smart-card side,
    `efs.rs` 17 = our server-side decode vs upstream's new `src/server.rs`), acceptor **14**
    (`connection.rs` 11), dvc **3** (`pdu.rs`, Soft-Sync vs upstream #1584). 139 total.
  - **Build cascade (forks fail before `src/` compiles):** (1) the dvc fork MUST go — upstream's newer
    `ironrdp-rdpeusb` needs upstream dvc's `DvcClientProcessor`, and the two-sided `[patch]` forces our old
    fork on everyone; (2) rdpdr fork: `efs.rs:1606` call now takes 5 args; (3) acceptor fork: connector
    `step()` gained a 4th param (3 sites) + a method gained an arg (4 sites); (4) with all three swapped
    for upstream, the vendored server has **37 errors** (`server.rs` 18, `rdpdr.rs` 15, `rdpeusb.rs` 3,
    `multitransport/mod.rs` 1) — mostly our own fork-only items (fingerprint fields, `ScardControlRequest`,
    Soft-Sync `TUNNELTYPE_UDPFEC{L,R}` → upstream `SoftSyncTunnelType`), plus upstream removals
    (`DrdynvcServer::get_channel_id_by_name`, `TsUrbResultPayload::Raw`). `src/` not reached yet.
  - **Structural:** upstream added `server/src/multitransport.rs` (clashes with our
    `src/multitransport/` dir — rename ours); upstream now has its OWN `ironrdp-rdpeudp` crate (name
    clash with `vendor/ironrdp-rdpeudp` — rename via `package =` or drop ours); stray committed
    `Cargo.toml.orig` in the vendored server to delete.
  - **Triage correction:** acceptor (3) is only half group-1 — the client MT flags are upstream, but our
    acceptor-side MT *offer* (`MultitransportOffer`, `multitransport_offered`) isn't (upstream offers via
    #1951) → goes with the UDP work.
  - **Order:** drop dvc fork (port Soft-Sync use) → rebase acceptor → rebase rdpdr (keep ESC) → rebase
    server (group 1 drop, group 3 keep, group 2 as-is, rename multitransport dir) → `src/` →
    tests → live mstsc/FreeRDP → 48–72 h soak incl. a headless mode → v0.10.0.
  - **▶ PROGRESS 2026-10-01: code steps DONE** (commits `accaf99`..`134d2e5`): dvc fork shrunk to one
    addition, acceptor/rdpdr/server re-vendored as upstream-verbatim + our files + marked hooks
    (`docs/ironrdp-divergences.md`; old log frozen in `docs/ironrdp-divergence-history.md`), `vendor/ironrdp-rdpeudp`
    → `vendor/macrdp-rdpeudp`, `src/` on the new API (`ConnectionHooks`, builder chain incl.
    `ConnectionPolicy::Preempt`). 266 tests pass; fmt/clippy/deny clean on macOS; Linux = CI.
    **NEXT — live tests:** ARC after a process RESTART (upstream HMAC now denies it), Preempt takeover,
    FreeRDP minimize (upstream now advertises SuppressOutput), `/gfx:progressive` decline, UDP (mstsc
    migrate-egfx, lossy audio, watchdog), RDPDR mstsc write + smart card, USB SelectConfiguration,
    audio/AAC, NSCodec on Windows App, iOS taps + horizontal-scroll SIGN; also from the audit
    caveats: a blank-recovery heal still works with the ARC cookie rotating on each reactivation,
    the UDP offer still reaches mstsc (it's now gated on the MCS message channel), and no URBDRC
    decode errors (upstream's stricter isoch-shaped completion decode). Then soak → v0.10.0 → close #182.
  - **▶ LIVE on the Mac mini 2026-10-01/02** (draft PR #194, entitled build, Windows App + sdl-freerdp from
    the MacBook). **PASS:** no-AVC `/gfx` client declined + stays up on legacy; FreeRDP minimize now sends
    SuppressOutput (suppress→resume, IDR on restore); FreeRDP in-process auto-reconnect (2 network drops
    overnight); Preempt takeover (Windows App evicted FreeRDP with ERRINFO, no ping-pong); Windows App
    reconnect after a process restart (normal NLA logon, no cookie rejection — a client that PRESENTS a
    stale cookie is still untested). **Found + fixed on main:** flaky pasteboard tests (#195), blank
    recovery firing after a slow login (#196, live-verified: 6.7 s login, no reactivation). **Not a
    regression:** client→mini clipboard intermittently missing on BOTH builds (see Deferred). **Also PASS
    (10-02):** FreeRDP drive read + write (byte-exact both ways, mkdir/rename/delete; run inside the
    session via `~/t.sh` — SSH can't touch the NFS mount); audio (Windows App, PCM, clear; FreeRDP
    negotiated AAC); NSCodec (Windows App with H.264 off: sharp picture, ~1.5 Mbit/s — upstream logs no
    codec choice, so that's inference + the `conn_test` canary). **Still to do:** mstsc UDP/RDPDR/smart
    card, USB, iOS. Mini helpers: `~/swap.sh bump|v096`, backups
    `~/macrdp.app.v0.9.6.prebump.bak` + `config.env.prebump.bak` + plist `.prebump.bak`.
  - **▶ LIVE 2026-10-28, FreeRDP 3.26 from the MacBook over ZeroTier, build cbd4aff.** **PASS:** H.264
    (picture live, checked by screenshot); AAC audio (client opened an AAC device, ~1,800 waves, 0
    decode errors); minimize → 0 bytes in (video paused + audio muted) → restored; drive (3 MB read and
    2 MB write byte-exact, append, mkdir + nested write, rename, delete — run in-session via
    `open -a Terminal x.command`, since SSH can't touch the NFS mount); clipboard both ways
    (sdl-freerdp only announces a local copy on focus-in — client behaviour); Preempt takeover with
    ERRINFO; `/gfx:progressive` declined to legacy, stayed up.
  - [x] **FIXED 2026-10-28 (vendored server divergence (30), d1412f7): falls back to a normal logon
    instead; test `conn_test::a_stale_auto_reconnect_cookie_falls_back_to_a_normal_logon`, mutation-checked;
    live-verified on the mini (restart under FreeRDP → one reconnect, normal logon, H.264, no lockout;
    rollback `~/macrdp.app.bump-cbd4aff.bak`). Raised upstream 2026-10-29 as Devolutions/IronRDP#2280 (fix + test on local IronRDP branch `scratch/arc-fallback`, PR on request); drop (30) once the pin carries a fix. Still to do: check mstsc.**
    Original report — **REGRESSION: a stale auto-reconnect cookie after a server restart denies the
    connection, evicts the live session and locks out the client's IP.** Repro: FreeRDP with
    `+auto-reconnect` connected, `launchctl kickstart -k` the agent. The client auto-reconnects
    presenting its old cookie; CredSSP succeeds (`auth outcome=success`), then
    `verify_auto_reconnect_cookie` fails → `send_access_denied` + `ServerError("cookie rejected")`
    (`crates/ironrdp-server/src/server.rs` ~4577, (clintcan/IronRDP)). FreeRDP keeps the cookie and retries ~3/s with its
    counter stuck at 0, and each try ends errored in < 1 s, so `auth_guard::classify_outcome` counts
    it as a Failure → `reject reason=lockout` after 5 (30 s, then 59 s), blocking every client from
    that IP. Preempt runs before the cookie check, so each try also EVICTS whoever is connected. `main`
    is unaffected (its div 13 never validated the returning cookie). Likely fix: on an invalid cookie,
    fall back to a normal logon (`is_auto_reconnect = false`, so the credential path still runs)
    instead of denying — check MS-RDPBCGR's ARC rules first, and raise it upstream. mstsc likely hits
    it too (it presents the cookie on auto-reconnect) — verify when at the Windows machine.
  - [ ] **After the bump lands: lock the vendor-crate CI steps (supply chain).** *(2026-11-20, #225:
    the server step now runs `--locked` on a checkout of clintcan/IronRDP; the rdpeudp step is left.)*
    The rdpeudp step, and
    the `ironrdp-server` unit-test step from #228, ran `cargo test --manifest-path vendor/…`
    with no `--locked` and no committed lockfile (`.gitignore` has `vendor/*/Cargo.lock`), so every CI
    run resolves crates.io fresh ("Locking 377 packages to latest…") and would execute a newly
    published malicious release. Contained (no secrets, `contents: read`, harden-runner audit-only,
    rust-cache keyed per job so release builds don't restore it), but unvetted code still runs.
    Fix: un-ignore + commit those two `Cargo.lock`s, generated once against the new pin, and add
    `--locked` to both steps; refresh them whenever a vendored crate changes. Running the server tests
    from the root lockfile instead doesn't work: `cargo test -p ironrdp-server --lib --locked` fails
    with "requires dev-dependencies and is not a member of the workspace" (checked 2026-10-27).
- [x] **DONE — the e258f6a0 bump shipped in v0.10.0 (#194); history below.** **THE PIN BUMP — scoped 2026-07-08, harvest-triggered, DECIDED: hold for now (do NOT bump
  opportunistically).** Current pin `879ffed` (2026-05-25, ~6 wk stale); a bump is all-or-nothing
  (15 git pins + all 6 vendor forks are version-coupled; breaking `core 0.1→0.2` / `pdu 0.7→0.8` /
  `dvc 0.5→0.7` / `server 0.10→0.12`) and churns every vendored crate, so it runs as its OWN
  dedicated effort + release, never a side task.
  **Trigger (whichever first):** (i) the small-PR wave merges — **FIRED 2026-07-30/31:
  #1453 + #1405 + #1418 + #1420 all MERGED; only #1404 still open (idle, now CONFLICTING).** So the
  harvest is now ripe — a bump past these merges deletes the acceptor (2)/(3-read)
  KLID+MT-flags, server (13) ARC-cookie, and rdpeusb (1) lenient-caps + (3)
  full-config divergences, on top of the six already-merged ones (#1302/#1373/#1397/#1319/#1332/
  #1335/#1341) — order ~11–12 deletions in ONE migration. NB rdpeusb (1)'s upstream form is the
  NEWTYPE reshape, so the bump REPLACES the vendored `Other(u32)` and shifts call sites
  `Usb32`→`USB_32`. **With rdpeusb (2) `usb_device==0` now filed as #1513, once it merges the ENTIRE
  `vendor/ironrdp-rdpeusb` fork de-vendors on the bump (div 1/2/3 upstream + div 4 drop-on-bump) —
  the first whole fork to go; other vendored forks (server div 16 etc.) still carry macrdp-specific
  divergences and stay.** Or (ii) a **~6-week staleness cap
  (early Aug 2026)** — upstream is refactoring code our divergences sit on (e.g. #1407 restructured
  rdpeusb), so waiting past the cap makes the re-vendor diff hairier; bump anyway if reviews stall.
  **Precondition:** the Tier 2.4 48–72 h soak has signed off the current baseline (don't churn the
  base mid-soak / before sign-off).
  **Execution checklist:** dedicated branch → re-copy the 6 forks at the new rev → DELETE the
  upstreamed divergences (the six reconciled 2026-07-08 + whatever the trigger wave adds) →
  re-apply the ~14 surviving divergences onto the refactored upstream code → adopt new APIs:
  follow-ups (a)+(b) above, plus EVALUATE upstream's new `autodetect_rtt` (builder,
  `Option<Arc<AtomicU32>>`) as a replacement for server divergence (15) RTT-cell → full gates
  (fmt/clippy/tests both OSes) → **live re-verification on real mstsc + FreeRDP** (H.264, audio,
  <!-- SERVER DIV 16 (URBDRC) — #1394 API-FIT INVESTIGATED 2026-08-02 (see project_upstream_ironrdp_open_prs):
  NOT a free bump deletion. #1394 landed in ironrdp-rdpeusb (sans-I/O) as UrbdrcControlServer +
  UrbdrcDeviceServer (DvcServerProcessor + backend traits, sync request-generating). macrdp's div 16
  is the HIGHER async layer (UsbHandle transfer API + UsbRouter completion router + ServerEvent::Urbdrc
  integration + urbdrc_factory seam). Path to DELETE div 16 is ALREADY being built upstream by uchouT
  (do NOT file a competing PR): (a) the ironrdp-server seam = uchouT's OPEN PR #1417 (adds
  ServerBuilder::with_usb_factory + src/urbdrc.rs + UsbDeviceHandle + per-device backend — near-exact
  match to div 16; blocked by #1416, stale 07-15); (b) when #1417+#1394 merge + pin bump, macrdp adopts
  upstream's with_usb_factory/UsbDeviceHandle/backend and DELETES crates/ironrdp-server/src/rdpeusb.rs (clintcan/IronRDP).
  Only constructive move for us: VALIDATE #1417 from macrdp's real-URBDRC-server perspective (like the
  #1509 validation) once it's unblocked. Track it, don't file. Pin-bump-era adoption. -->
  clipboard, RDPDR, blank-recovery, USB if entitled) → ship as its own release with nothing else
  in it. **Watch items:** issue #1352 (pdu spec-line split would rename macrdp's direct
  `ironrdp-pdu` dep) and egfx breaking changes. Est. 1–2 focused days + verification.
  - **▶▶▶ DRY-RUN RECON DONE 2026-08-03 (3-agent read-only sweep vs upstream `a5d1c682fd`; NOTHING
    built/merged — a breakage MAP, not the bump).** Corrected facts (the guessed versions above were
    low): pin `879ffed8`→`a5d1c682fd` = **133 commits** (May 25→Aug 3, mix 47 fix/47 feat/**6 refactor**
    /13 breaking-`!`). Real version bumps: **core 0.1.5→0.2.1, pdu 0.7→0.9, dvc 0.5→0.8, svc 0.6→0.8,
    egfx 0.1→0.3, graphics 0.7→0.9, rdpsnd 0.7→0.9, acceptor/async/tokio/connector 0.8→0.10,
    server 0.10→0.13, rdpdr 0.5→0.7** (all breaking — all-or-nothing confirmed). **MSRV 1.89→1.94**
    (local rustc 1.97.1 ✅ not a blocker). Toolchain adds: `rand 0.9` direct dep + tokio `time` feature.
    **THE SINGLE MOST IMPORTANT FINDING: `ironrdp-core` 0.1→0.2 is ADDITIVE** — `Encode`/`Decode`
    traits, `ReadCursor`/`WriteCursor`, `ensure_size!`/`invalid_field_err!`, `EncodeError`/`DecodeError`
    all byte-identical (only a `NonEmpty` export added). So the foundational layer does NOT ripple —
    every custom-PDU impl in the forks + rdpeudp re-compiles near-unchanged; the divergences are
    RE-WIRING work, not rewrites. This caps the whole blast radius.
    **src/ (macrdp own code) edit surface = SMALL-MEDIUM (~half day), only 2 release-path files:**
    (i) `src/audio.rs` — rdpsnd handler rewrite for #1359's `NegotiatedFormat` API (`choose_format` +
    fallible `start(&NegotiatedFormat)`); a NET SIMPLIFICATION — delete `choose_audio_format` + its
    wFormatNo unit tests (the crate now owns that arithmetic; the client-vs-server-index footgun becomes
    *unrepresentable*), return `common.first()` (AAC-ahead-of-PCM falls out). (ii) `src/h264.rs` —
    `GraphicsPipelineHandler::on_frame_ack` gained a 3rd param `total_frames_decoded: u32` (#1345);
    trivial add-and-ignore (resist wiring it into blank-recovery mid-bump). PLUS `src/conn_test.rs`
    (test-only, INVISIBLE to `--release` — don't declare done pre-`cargo test`): `NoAudio` handler sig +
    `Config { connection_type: gcc::ConnectionType::Lan, .. }` new required field. cliprdr
    `ClipboardMessage` gained `SendInitiateFileCopy` — macrdp matches individual arms (no exhaustive
    match) so should compile clean; verify it stays `#[non_exhaustive]`.
    **Vendored forks — retirement map (verified present at `a5d1c682fd`, not just from logs):**
    • **rdpeusb → FULLY RETIRES** (first whole fork to go): all 4 divs upstream (div1 #1418 newtype+
      `USB_32`, div2 #1513 narrowed `usb_device` match, div3 #1420 `trailing`, div4 #1321 guards). BUT
      upstream is `publish=false` → "retire" = convert path-dep to a **git-pin `[patch]` entry** (keep the
      `ironrdp-str` pin), NOT a crates.io version. `SupportedUsbVer::Usb32`→`::USB_32` at call sites.
    • **rdpdr → stays vendored, near-TRIVIAL re-apply** — upstream still strictly client-only (no
      `SvcServerProcessor`, no server-dir MS-RDPESC); the exact files macrdp augments (`pdu/efs.rs`,
      `pdu/esc/`, `pdu/mod.rs`) have ZERO churn between the revs.
    • **rdpeudp → keep-forever, compiles CLEAN** — no upstream twin; depends only on `ironrdp-core`,
      every imported symbol still exported, no sig changes. Just bump its internal `[patch]` rev in lockstep.
    • **dvc → sheds div2 (close-hook, upstream #1302 Drop-based close), keeps Soft-Sync (div1)** —
      `pdu.rs` unchanged so the Soft-Sync structs re-apply trivially; only two small `process()` arms
      re-place onto churned `server.rs`(+181)/`client.rs`(+110). RE-APPLY-easy/medium.
    • **acceptor → RE-APPLY-MEDIUM (highest-effort survivor after server)** — read divs all retire
      (honor-size unified into `set_honor_client_desktop_size(Option<DesktopSize>)` w/ #1404 clamp; KLID
      #1397; MT-flags #1453). Persists for the **M3c UDP-offer machinery + client-fingerprint fields**,
      re-applying onto a **+252-churned `connection.rs`** (`finalization.rs` unchanged → channel-skip clean).
    • **server → 6 delete-free, ~15 re-apply.** DELETE: (5)SuppressOutput #1319, (6)NSCodec #1332,
      (7)QOI #1335/#1341, (9)honor-size #1373/#1404, (13)ARC #1405/#1509, (17)wheel-decode (now fixed in
      ironrdp-pdu `input/mouse.rs` itself). Each of (6)/(9)/(13) still costs a small macrdp-side wiring
      change (enable `nscodec` feature; `bool`+`_max`→`Option<DesktopSize>`; `(logon_id,random_bits)`→
      `Option<ServerAutoReconnect>`). **The 3 HARDEST re-applies (where the effort concentrates):**
      **(23) auth-gated 2nd-client preemption** — restructures `run()` into a race loop + `Box→Rc` for ALL
      factories + hand-duplicates a `run_connection` that **upstream itself just refactored** into
      `run_connection_with(TransportTls{Managed,AlreadyDone})`; **(12) UDP multitransport** module wired
      into that same moved `run_connection`/`run` path; **(2)+(3) audio `dispatch_audio` carve-out** —
      rebuild over the changed rdpsnd `start()` API (upstream may have independently fixed the
      wFormatNo-indexes-client-list bug we documented). Sharp cross-cutting hazards: the
      `run_connection_with`/`TransportTls` refactor (hits div-18 `on_authenticated` + div-23), `run()` now
      TRIPLE-purposed (upstream `GetLocalAddr`/`AutoDetectRttRequest` + div-15 RTT sample + div-23 race),
      the **`ServerEvent` enum union** (upstream added `SetAutoReconnectCookie`/`GetLocalAddr`/
      `AutoDetectRttRequest`; fork added `Rdpdr`/`Urbdrc`/`Camera`/`EvictedByOtherConnection` — merge both,
      reconcile every dispatch arm), and egfx churn (compositor.rs +1217, so the div-14 `on_ready` AVC seam
      may have shifted). Also note **#1501** (session-resume via ARC, `pdu,session,connector,server!`)
      overlaps our div-13/div-18 ARC surface — upstream now owns cookie send+validate+rotate (#1405/#1509),
      so most of the ARC divergence is upstream; re-check what's left. **Graph risk:** `ironrdp-error 0.1→0.2`
      ripples every crate's error type — lockfile-check nothing pins error 0.1.
    **REVISED EFFORT (supersedes "1–2 days"):** src/ ~half day; rdpeusb retire + rdpeudp/dvc/rdpdr re-sync
    ~1 day (mechanical); acceptor M3c re-apply ~1 day; **server fork ~15 re-applies incl. the 3 hard ones
    = the bulk, several days.** Realistically **~1 focused week**, dominated by the server fork, still gated
    behind soak sign-off. STEP 1 of the real bump = an empirical `cargo build` to convert this map into
    ground-truth compiler errors (the dry-run was analytical, no build attempted). See
    `[[project_pin_bump_dry_run]]`.
- Upstream-ability of the remaining divergences was surveyed 2026-07-01 (don't re-survey; ranking
  in `project_upstream_ironrdp_open_prs` memory). The other "quick" items (RDPDR decode halves,
  AudioWave `duration_ms`, keyboard-layout handle) are **held** — no upstream consumer yet, so they
  belong with their larger feature (server-RDPDR processor, audio-lag model), not standalone PRs.
