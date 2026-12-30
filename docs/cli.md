# Commands & CLI reference

```bash
cargo build                    # debug build
cargo build --release          # release build (LTO, ~30s)
cargo run                      # prompts for password, runs against PAM
cargo run -- --skip-auth --password test  # bypass PAM for quick tests
cargo run -- --virtual-display --width 1920 --height 1080  # headless remote desktop, local screen untouched
cargo test                     # run all tests
cargo clippy --all-targets -- -D warnings  # lint as errors
cargo fmt                      # format
RUST_LOG=debug cargo run       # crank logging for troubleshooting
```

Useful CLI flags (see `src/main.rs::Args` for the full set):
```
--bind 0.0.0.0:3390       # listen address
--username NAME           # default: $USER
--password PASS           # avoid the interactive prompt (logs are warned)
--password-file PATH      # read the password from a file (not visible in `ps`); the file
                          #   must be yours with mode 600 and no ACL, else macrdp refuses
                          #   it. Only a regular file: pipes, `<(...)` and /dev/stdin are
                          #   refused.
                          #   Config key PASSWORD_FILE (turns the USE_KEYCHAIN default off;
                          #   an explicit USE_KEYCHAIN=1 with it is an error)
--skip-auth               # bypass PAM (also skips password validation)
--width  / --height       # override autodetected display size. With --virtual-display
                          #   (VD_WIDTH/VD_HEIGHT) the display's starting size; with
                          #   client-resolution auto-adopt on (the default) it starts
                          #   instead at the last size it was re-moded to, kept in
                          #   ~/Library/Application Support/macrdp/last-session-size,
                          #   so a returning client's first connect needs no re-mode
                          #   (that first connect took ~16 s instead of <1 s). Delete
                          #   the file to start at VD_WIDTH/VD_HEIGHT again.
--hidpi                   # capture the primary display at backing (Retina) pixels
                          #   instead of logical points (~4x pixels; crisp; best
                          #   with H.264). Ignored with --width/--height
                          #   or --virtual-display. macOS-only. Also disables live
                          #   client-driven resize (a resized client window is
                          #   silently ignored) — resize needs the client-resolution
                          #   auto-adopt path, which --hidpi pins off, same as it
                          #   pins the initial connect-time size.
--virtual-display-hidpi   # make the --virtual-display a Retina-style 2x display.
                          #   The session size (--width/--height, or what the
                          #   client requests) is its PIXEL count; macOS lays the
                          #   UI out at half that in points — e.g. a client asking
                          #   for 3456x2168 gets a sharp desktop that looks like
                          #   1728x1084. Set VD_WIDTH/VD_HEIGHT to twice the size
                          #   you want the UI to look. Scales for session widths of
                          #   ~1440-4096 px; outside that macOS runs it 1:1 (logged
                          #   as a warning). ~4x the pixels of the same apparent
                          #   size without it. Live resize and auto-adopt keep
                          #   working. Needs --virtual-display. Config: VD_HIDPI=1.
                          #   The client must request Retina pixels (Windows App:
                          #   "Optimize for Retina displays"); a client asking for
                          #   point-size resolution gets UI twice as big.
--virtual-display-hidpi=auto # the display stays HiDPI; each connection picks
                          #   the UI scale from the client's announced desktop
                          #   scale factor (Client Core Data). A 2x client (scale
                          #   >= 200; Windows App with "Optimize for Retina
                          #   displays") gets the UI at half its size, captured
                          #   1:1; any other client gets the UI at its own size,
                          #   captured down from the 2x backing. Normal-size UI
                          #   either way. 1x clients wider than ~2048 px fall back
                          #   to half-size UI. Config: VD_HIDPI=auto.
--multi-monitor           # EXPERIMENTAL (docs/multi-monitor-design.md). One remote monitor per
                          #   client monitor (mstsc "Use all my monitors"): the
                          #   --virtual-display serves the client's primary monitor
                          #   and macrdp adds a virtual display per other monitor,
                          #   arranged like the client's, right of the Mac's own
                          #   displays. The size cap applies per monitor. Needs
                          #   --virtual-display; refused with the headless modes and
                          #   --no-client-resolution for now. With
                          #   --virtual-display-hidpi, multi-monitor sessions run at 1x
                          #   and one-monitor sessions keep the HiDPI behaviour.
                          #   Each monitor gets its own capture and H.264 surface
                          #   (needs H.264 for that; otherwise legacy bitmaps).
                          #   A layout the client changes mid-session (a monitor's
                          #   resolution, say) is applied in place, 2-6 s after the
                          #   client reports it. Works live on mstsc and Windows App
                          #   on Windows with two monitors. Config: MULTI_MONITOR=1.
                          #   MACRDP_MULTI_MONITOR_MAX (config MULTI_MONITOR_MAX,
                          #   1-16) overrides the most monitors a mid-session layout
                          #   may have (default: the session's count, at least 2).
--fps N                   # default 60, or 15 with --no-h264
--cursor-scale MULT       # pointer size multiplier (default 1.0 = native macOS
                          #   size, hotspot-exact). Bump (e.g. 1.5/2.0) if your
                          #   client upscales the desktop but draws the pointer
                          #   at native pixels, making it look small.
                          #   Config key: CURSOR_SCALE.
--keyboard-layout SPEC    # Force a non-US layout (name like `french`/`de`/
                          #   `azerty`, a Windows KLID like 0x040C, or a macOS
                          #   input-source id) instead of auto-detecting from the
                          #   client. `none` disables translation. Keys are
                          #   translated via UCKeyTranslate and posted as Unicode;
                          #   the Mac's own input source is untouched. The layout
                          #   must be installed on the Mac. Auto-detect is the
                          #   default (no flag needed). macOS-only.
--map-ctrl-to-cmd         # Remap Windows editing shortcuts (Ctrl+C/V/X/A/Z/S/F/
                          #   N/T/W/O/P/R/G/comma, + Shift variants) to their Cmd
                          #   equivalents so Windows muscle memory drives macOS
                          #   copy/paste. Off by default (Q excluded; nav keys
                          #   untouched). Auto-suppressed when a terminal is
                          #   frontmost so Ctrl+C stays SIGINT. Also remaps a
                          #   LEFT Ctrl+click -> Cmd+click, so a Windows-style
                          #   Ctrl+click on a link opens it in a new tab instead
                          #   of a secondary click (right/middle click and
                          #   scroll keep the real modifiers). macOS-only.
--alt-q-quit              # Deliver Option+Q (Alt+Q from the client) as Cmd+Q
                          #   so a Windows client can quit the focused app
                          #   without the Windows key. Off by default. Plain
                          #   Option only (Option+Shift+Q is NOT sent as
                          #   Cmd+Shift+Q = log out). Config ALT_Q_QUIT=1.
                          #   macOS-only.
--no-remap-apps LIST      # Comma-separated bundle ids where --map-ctrl-to-cmd is
                          #   suppressed, on top of the built-in terminal list —
                          #   for editors with an embedded terminal that can't be
                          #   auto-detected (e.g. com.microsoft.VSCode). macOS-only.
--reverse-scroll          # Reverse the mouse-wheel direction (both axes) for the
                          #   remote session. For a Mac with natural scrolling on,
                          #   where a local tool (LinearMouse etc.) un-reverses the
                          #   physical wheel but can't see macrdp's scroll events.
                          #   Off by default. Config: REVERSE_SCROLL=1. macOS-only.
--enable-mac-pointer-moves # Send the Mac pointer position to the client when the
                          #   pointer moves on the Mac (local mouse or trackpad,
                          #   an app that warps it), not by the client's input.
                          #   Off by default: tested with mstsc only.
                          #   Config: ENABLE_MAC_POINTER_MOVES=1. macOS-only.
MACRDP_MODS_RESYNC_IDLE_MS=10000  # env-only: after this many ms with no input,
                          #   held modifiers are presumed stale and cleared on the
                          #   next input event (a key-up lost when the client lost
                          #   focus would otherwise turn every click into a
                          #   secondary click). 0 disables the idle trigger; the
                          #   per-connection reset still applies. Independent of
                          #   --map-ctrl-to-cmd.
MACRDP_TCP_DROP_SECS=10   # config TCP_DROP_SECS: drop an RDP connection after
                          #   about this many seconds without hearing from the
                          #   client (TCP keepalive, plus a limit on unacknowledged
                          #   data, which can take a few seconds longer). Default:
                          #   10 with --lock-on-disconnect (and the blanking mode
                          #   it needs); off otherwise. macOS on its own can keep
                          #   a dead connection for a minute or more after the
                          #   network went away, and lock-on-disconnect waits for
                          #   it. An outage longer than this ends the session, and
                          #   not every client reconnects by itself. In a blanking
                          #   mode the Mac's screen then shows the desktop until
                          #   the client reconnects or the lock starts; with
                          #   --detach-primary on macOS 26 the server also
                          #   restarts (#168). Without lock-on-disconnect the
                          #   shield stays up through such an outage, which is why
                          #   it is off there. 0 = macOS's own timing;
                          #   at most 3600. Applies to TCP connections, not the
                          #   relay socket's.
--no-client-resolution    # Don't adopt the resolution the client requests at
                          #   connect (the auto-adopt default). Auto-adopt
                          #   applies on the mirror-primary path when no
                          #   --width/--height/--hidpi is given, AND on
                          #   --virtual-display (the vd is re-moded to the
                          #   client's size; --width/--height are its initial
                          #   size, not a pin). With this flag the session is
                          #   served at the startup-resolved size (native
                          #   display size, or the --width/--height vd size)
                          #   and live client-driven resize is disabled too —
                          #   it rides the same auto-adopt gate.
--stretch                 # On the auto-size path, fill the client frame instead
                          #   of the default aspect-preserving letterbox/pillarbox.
                          #   No effect with --width/--height or matching aspect.
--max-client-size WxH     # Cap the resolution a client can request on the
                          #   auto-adopt path (e.g. 2560x1440). Default
                          #   4096x2304: a larger H.264 frame is above level
                          #   5.2, or wider/taller than mstsc shows (4096).
                          #   Requests above the cap are clamped
                          #   per-dimension. Each dimension must be in [200,
                          #   8192]. No effect off the auto-adopt path. Config:
                          #   MAX_CLIENT_SIZE. Mirrors upstream IronRDP #1404.
--shield-primary          # Third headless blanking mechanism, alternative to
                          #   --detach-primary / --capture-primary (mutually
                          #   exclusive with both; needs --virtual-display).
                          #   Covers every physical panel with an opaque BLACK
                          #   WINDOW drawn by the bundled macrdpshield helper
                          #   instead of gamma-blacking a captured display.
                          #   Two wins over --capture-primary:
                          #     (1) the Mac CAN STILL BE LOCKED. capture-primary
                          #         silently prevents locking (loginwindow can't
                          #         draw onto a CGDisplayCapture'd display), so a
                          #         capture-primary Mac is physically unsecured.
                          #     (2) no ~250 ms desktop flash on a live client
                          #         resize — a window survives a display
                          #         reconfiguration, whereas macOS RESETS gamma
                          #         on one (that flash is unfixable with gamma).
                          #   Trade-off: without the capture the local pointer is
                          #   NOT confined, so a person at the machine can move it
                          #   and disturb the remote cursor. Their clicks are
                          #   swallowed by the shield; their keystrokes go where
                          #   focus already was (capture never blocked the
                          #   keyboard either, so that part is unchanged).
                          #   STATUS: the Mac locks AND the lock screen is
                          #   visible (live-verified) — by default it keeps the
                          #   PHYSICAL panel main so loginwindow draws the lock
                          #   there. COST (2nd-machine-confirmed): the
                          #   remote desktop then has NO menu bar / Dock (they
                          #   stay on the shielded physical panel) — usable via
                          #   Ctrl+Alt+G to gather windows onto the visible vd.
                          #   MACRDP_SHIELD_
                          #   KEEP_PHYSICAL_MAIN=0 gives the old vd-as-main
                          #   behaviour (Dock on the vd, but lock screen invisible
                          #   locally). See docs/known-quirks.md.
                          #   Fail-safe, precisely: a MISSING helper binary aborts
                          #   startup. An UNREACHABLE helper at connect time only
                          #   warns — the session proceeds with the desktop
                          #   visible. SHOW/HIDE are acknowledged (the helper
                          #   replies with the count it actually covered) and the
                          #   mode refuses to engage if that is short, so the
                          #   failure is at least detected. If the helper dies
                          #   mid-session the panel becomes visible and nothing
                          #   restarts it.
                          #   SINGLE-PANEL hardware (a MacBook with no external
                          #   display): macOS auto-mirrors the vd onto the
                          #   built-in panel, so on connect the mode BREAKS that
                          #   mirror (process-scoped; auto-reverts on crash,
                          #   restored on disconnect — and on a failed engage)
                          #   and moves the panel aside so app windows land on
                          #   the display the client sees. Side effects there:
                          #   the vd becomes the system main display (lock-
                          #   while-shielded is UNVERIFIED on this hardware),
                          #   and when the vd is larger than the panel the Dock
                          #   + menu bar land on the vd — so the remote gets
                          #   them despite keep-physical-main. See the shield
                          #   single-panel note in docs/known-quirks.md.
                          #   Config: PRIMARY_MODE=shield.
                          #   Env: MACRDP_SHIELD_HELPER (path override, debug
                          #   builds only; release builds use the bundled
                          #   helper). macOS-only.
--main-display-while-connected  # While a client is connected, the session's primary
                          #   display is the Mac's main display: the Dock, the menu
                          #   bar and new windows appear remotely, and the Mac's own
                          #   screen stays on as a secondary display to the right.
                          #   On the last disconnect the Mac's display is main again,
                          #   and windows come back to it (as with
                          #   --restore-windows-on-disconnect, which this implies:
                          #   windows opened during the session are on the virtual
                          #   display).
                          #   Plain --virtual-display mode, multi-monitor included;
                          #   refused with the headless modes and --make-primary,
                          #   which already do this. While it's on, a lock started at
                          #   the Mac draws on the virtual display, not the Mac's own
                          #   screen. Config: MAIN_DISPLAY_WHILE_CONNECTED=1.
--restore-windows-on-disconnect  # Make windows follow you between the local
                          #   built-in screen and the remote virtual display
                          #   (opt-in; needs --virtual-display: works in plain
                          #   mode, multi-monitor included, and in the
                          #   detach/capture/shield modes).
                          #   By default the virtual display is process-lifetime,
                          #   so on disconnect its windows stay stranded on the
                          #   (now off-screen) virtual display — invisible on a
                          #   laptop's built-in panel until you reconnect. With
                          #   this flag, the last-client disconnect sweeps those
                          #   windows back onto the built-in screen (Mac usable
                          #   locally) and a reconnect auto-gathers them onto the
                          #   virtual display the client sees (no Ctrl+Alt+G).
                          #   Reuses the Ctrl+Alt+G gather machinery. Config:
                          #   RESTORE_WINDOWS_ON_DISCONNECT. macOS-only.
--lock-on-disconnect      # EXPERIMENTAL. Lock the local macOS session when the last
                          #   RDP client genuinely disconnects (opt-in; needs
                          #   --detach-primary/--capture-primary/--shield-primary).
                          #   Fires via `open ScreenSaverEngine.app` after the
                          #   existing disconnect-confirmation grace PLUS an extra
                          #   tunable safety buffer (default ~25s total) to reduce
                          #   the chance of locking mid a blank-recovery self-heal
                          #   reconnect, which can legitimately take up to ~12-15s.
                          #   NOTE: the older `CGSession -suspend` menu-extra trick
                          #   no longer exists as of macOS 26 — ScreenSaverEngine is
                          #   the current mechanism, and it's only an actual
                          #   password-required lock if the account has "require
                          #   password" set to Immediately (`sysadminctl
                          #   -screenLock status`) — macrdp doesn't check or change
                          #   that setting, but warns at startup if it isn't. This is
                          #   a heuristic timer, not a guarantee — see the
                          #   lock-on-disconnect note in known-quirks.md. Never fires
                          #   on server shutdown/kill, only on a genuine
                          #   last-client-disconnect. Config: LOCK_ON_DISCONNECT.
                          #   A client still reconnecting when the timer ends
                          #   holds the lock until it connects (capped at 30 s,
                          #   so an unauthenticated peer can only delay it).
                          #   MACRDP_LOCK_ON_DISCONNECT_DELAY_MS / config
                          #   LOCK_ON_DISCONNECT_DELAY_MS (default 22500 — the extra
                          #   buffer beyond the ~2.5s reactivation grace) tunes the
                          #   safety margin: lower for a snappier lock at higher
                          #   false-positive risk, raise it on a slow/lossy link.
                          #   Verified on one machine, one macOS version; rests on a
                          #   private lock-state API. macOS-only.
--auto-unlock             # EXPERIMENTAL, opt-in (default OFF; config AUTO_UNLOCK=1).
                          #   When an RDP client reconnects while the local screen
                          #   happens to be locked — for ANY reason, not just a lock
                          #   --lock-on-disconnect caused — try to unlock it by
                          #   typing the same password already validated by PAM at
                          #   startup and proven by this connection's own RDP auth.
                          #   Needs one of the three headless modes above (same
                          #   watcher). Off by default: the effect lands on the
                          #   PHYSICAL machine — once it fires, anyone standing at
                          #   that Mac has a live desktop, and it undoes a lock it
                          #   did not set (someone may have locked it deliberately).
                          #   Skips the attempt (no submission spent, tries again on
                          #   the next reconnect) if Caps Lock is on or the active
                          #   keyboard layout can't produce every password character.
                          #   Caps a shared, per-lock budget of actual Return
                          #   submissions (not calls) at 2 — a failure is almost
                          #   certainly a wake/timing issue rather than a wrong
                          #   password, but macOS's PAM throttle gives only 3 free
                          #   attempts, so this stays under that margin regardless of
                          #   how many times a client reconnects while still locked.
                          #   On exhausting the budget, a loud alert fires once
                          #   (sound + best-effort notification + log) and it won't
                          #   retry until a successful unlock or a macrdp restart.
                          #   Skipped entirely under --skip-auth (no PAM-validated
                          #   password to reuse). Verified on one machine, one macOS
                          #   version, one keyboard layout; rests on typing real
                          #   keycode events into a secure field and a private
                          #   lock-state check. See the auto-unlock note in
                          #   known-quirks.md. macOS-only.
--no-h264                 # legacy bitmaps only; by default the display is H.264 over
                          #   EGFX (AVC420). Config key: ENABLE_H264=0. (--enable-h264
                          #   is still accepted and does nothing.)
--h264-max-unacked-frames N # cap how many shipped frames may be awaiting the
                          #   client's FrameAcknowledge on the TCP path; past it,
                          #   captures drop (10 fps trickle) until the client
                          #   catches up. Bounds lag when the client decodes at
                          #   about the rate we send (otherwise every burst
                          #   leaves a backlog that drains for seconds). 0 = off
                          #   (default). Try 3-4. The --flush-frames
                          #   re-sends are exempt, so the last change still shows.
                          #   Config: H264_MAX_UNACKED_FRAMES.
--bitrate N               # H.264 bitrate ceiling in Mbps (default 6; only with
                          #   H.264). With --adaptive-bitrate it's the
                          #   ceiling the encoder backs off from under congestion;
                          #   otherwise a fixed target. Config key: BITRATE.
--keyframe-interval SECS  # periodic IDR safety net (default 2; only with H.264)
--flush-frames N          # trailing skip-P-frames re-sent after each change to drain
                          #   mstsc's presentation buffer (default 4; 0 disables; H.264)
--capture-nv12            # EXPERIMENTAL (H.264 only): ScreenCaptureKit delivers
                          #   full-range BT.709 NV12 (GPU-converted) and VideoToolbox
                          #   encodes those buffers directly — no per-frame CPU colour
                          #   conversion or copy (14.3 → 3.3 ms CPU/frame at 3456x2168).
                          #   Frames sent as legacy bitmaps are converted back to BGRA.
                          #   Config key: CAPTURE_NV12.
--no-lossless-text        # Do not send text losslessly (default ON, H.264
                          #   only): each H.264 frame updates only the changed 32-px
                          #   tiles, and 200 ms after the screen stops changing, the
                          #   changed tiles with few colors (text, UI) go again as
                          #   ClearCodec (lossless). Single-monitor sessions; not with
                          #   --capture-nv12. Config key: LOSSLESS_TEXT=0.
--enable-aac              # Compress RDPSND audio as AAC-LC (WAVE_FORMAT_AAC_MS)
                          #   instead of raw PCM; ~11x less bandwidth. PCM fallback is
                          #   automatic for clients without AAC decode. Adds ~40-50 ms
                          #   latency, so off by default.
--aac-bitrate BPS         # AAC target bitrate (default 128000; only with --enable-aac)
--enable-drive-redirection # RDPDR drive redirection (opt-in, read-write): the
                          #   client redirects its local drive and the Mac mounts
                          #   each as a real NFS volume in Finder. The client must
                          #   opt in too (mstsc Local Resources → Drives; FreeRDP
                          #   /drive:NAME,PATH). macOS-only.
--enable-smartcard-redirection # RDPDR smart-card redirection (opt-in,
                          #   MS-RDPESC): the client redirects its smart-card
                          #   reader and macOS apps use the card through it.
                          #   Needs the PC/SC IFD handler installed once
                          #   (packaging/install-ifd-handler.sh) + a USB trigger
                          #   device. Client opts in too (mstsc Local Resources →
                          #   More → Smart cards; FreeRDP /smartcard). macOS-only.
--enable-usb-redirection  # EXPERIMENTAL, opt-in (default OFF). Generic USB
                          #   redirection (MS-RDPEUSB / URBDRC): the client redirects
                          #   a USB device and the Mac presents it as a REAL local
                          #   device — e.g. a redirected flash drive mounts in Finder.
                          #   Presented via a user-space virtual USB host controller
                          #   (IOUSBHost UserHCI), so it needs the entitled
                          #   signed+provisioned build (the
                          #   com.apple.developer.usb.host-controller-interface
                          #   entitlement); a plain build logs "controller
                          #   unavailable" and no-ops. Mass storage verified
                          #   end-to-end (mounts + read/write) AND HID-input:
                          #   a redirected Xbox controller is a live gamepad on
                          #   the Mac (verified Linux FreeRDP 2026-07-08, cold-start
                          #   incl., no server change — just release the client's
                          #   own driver so the interface is claimable). Other
                          #   classes (audio, etc.) untested; retract/hot-unplug +
                          #   multi-device not yet done. Client opts in too. mstsc: first ENABLE the
                          #   Group Policy "Allow RDP redirection of other supported
                          #   RemoteFX USB devices from this computer" (Computer
                          #   Config → Admin Templates → Windows Components → Remote
                          #   Desktop Services → Remote Desktop Connection Client →
                          #   RemoteFX USB Device Redirection) + reboot, THEN the
                          #   device appears under Local Resources → More → USB;
                          #   FreeRDP /usb:... needs no policy. mstsc STATUS: a device
                          #   now ENUMERATES + CONFIGURES + negotiates its format over
                          #   mstsc (SelectConfiguration succeeds, control transfers +
                          #   UVC probe/commit complete), but the client does NOT
                          #   deliver the actual video/data frames — a webcam's real
                          #   video rides mstsc's separate "Video capture devices"
                          #   camera-redirection channel (not implemented), so a
                          #   camera enumerates but doesn't stream. mstsc excludes
                          #   mass storage from its RemoteFX USB list (that rides
                          #   Drives/RDPDR). As far as is known, the first OSS RDP
                          #   *server* to present a redirected USB device. macOS-only.
                          #   See docs/usb-redirection-feasibility.md.
--enable-camera-redirection # Opt-in (default OFF). Camera redirection (MS-RDPECAM):
                          #   the client redirects its WEBCAM and macrdp presents it
                          #   as a REAL macOS camera ("macrdp Camera") selectable in
                          #   Photo Booth / Zoom / FaceTime / Teams. The client
                          #   opts in too (mstsc: Local Resources → More → Video
                          #   capturing devices; enable BEFORE connecting).
                          #   Pipeline: H.264 samples over the RDCamera DVC →
                          #   VideoToolbox decode → 420v CVPixelBuffer → CoreMediaIO
                          #   sink (zero-copy) → a CoreMediaIO Camera SYSTEM
                          #   EXTENSION that presents the device. LIVE-VERIFIED on
                          #   mstsc (~30 fps, 1080p). This is how mstsc redirects a
                          #   webcam — the raw-USB path can't (it refuses those
                          #   bulk reads with 0x8007001f).
                          #   REQUIRES the camera system extension to be installed +
                          #   activated once (macrdpController.app → "Enable macrdp
                          #   Camera…", needs the entitled/notarized build) — see
                          #   docs/camera-extension-setup.md. Without it macrdp still
                          #   negotiates + decodes, it just has no camera to feed.
                          #   Debug: MACRDP_CAMERA_DUMP=1 additionally writes the raw
                          #   H.264 elementary stream (~10 MiB cap) + the first few
                          #   decoded frames as PNG to $TMPDIR and logs average luma
                          #   (off by default). macOS-only.
--enable-microphone-redirection # EXPERIMENTAL, opt-in (default OFF). Microphone
                          #   redirection (MS-RDPEAI, the AUDIO_INPUT DVC): the client
                          #   redirects its MIC and macrdp presents it as a real macOS
                          #   input device, "macrdp Microphone". The client opts in too
                          #   (mstsc: Remote audio → Settings → Record from this
                          #   computer; FreeRDP: /microphone).
                          #   Pipeline: PCM over AUDIO_INPUT → a shared-memory ring
                          #   (src/audin/shm_sink.rs, created only once the mic is
                          #   negotiated, or when an authenticated session starts
                          #   with --mic-on-demand; 0644, wiped + unlinked at session
                          #   end) → a
                          #   CoreAudio AudioServerPlugIn inside coreaudiod
                          #   (audioplugin/macrdp_mic.c) that reads it read-only.
                          #   Float32 stereo 44.1 kHz; ~100 ms latency bound; silence
                          #   when idle. Only 16-bit PCM 44.1 kHz is accepted (no
                          #   resampler); a client that can't offer it gets no mic
                          #   (logged) — mstsc offers it.
                          #   REQUIRES the driver installed once in
                          #   /Library/Audio/Plug-Ins/HAL (admin prompt + coreaudiod
                          #   restart): the controller's Settings → Media →
                          #   Microphone, or Contents/Resources/install-audio-plugin.sh.
                          #   Without it macrdp negotiates + receives but has no
                          #   device to feed. Other local accounts can read a live
                          #   stream (docs/macos-gotchas.md (5)).
                          #   Debug: MACRDP_MIC_DUMP=1 (config MIC_DUMP=1) writes the
                          #   received PCM to a WAV under $TMPDIR INSTEAD of feeding
                          #   the device. macOS-only (the device half).
--mic-on-demand           # EXPERIMENTAL, opt-in (default OFF), with
                          #   --enable-microphone-redirection (config MIC_ON_DEMAND=1).
                          #   Don't open AUDIO_INPUT at connect: create it (upstream's
                          #   ServerEvent::CreateDynamicChannel) when Core Audio reports
                          #   a process recording from "macrdp Microphone"
                          #   (kAudioDevicePropertyDeviceIsRunningSomewhere, polled
                          #   4x/s), and close it (CloseDynamicChannel) 5 s after the
                          #   last one stops; MS-RDPEAI has no close message of its
                          #   own. The feed segment exists for the whole session, so
                          #   the device stays listed. src/audin/on_demand.rs (#453).
                          #   Ignored, with a warning, without mic redirection.
--no-lazy-paste           # Opt out of lazy Windows→Mac file paste (default ON).
                          #   Lazy streams bytes on Cmd-V (NSFilePresenter) with native
                          #   "Preparing to paste" progress and lower chunk parallelism;
                          #   --no-lazy-paste reverts to eager download + auto-paste hack.
--no-rich-clipboard       # Copy plain text + images only. By default rich text
                          #   (Windows HTML Format / Rich Text Format <-> Mac
                          #   public.html / public.rtf) crosses the clipboard both
                          #   ways. A Windows->Mac copy then fetches the formatted
                          #   version too — extra traffic per copy on a thin link.
                          #   Config key: RICH_CLIPBOARD=0.
--enable-udp-multitransport # Opt-in (default OFF; feature-gated by
                          #   the `multitransport` cargo feature). Offers RDP UDP
                          #   multitransport (MS-RDPEMT over reliable RDPEUDP) and
                          #   binds a UDP listener on the same address/port as TCP.
                          #   On its own EGFX stays on TCP (the proven safe spike);
                          #   pass --udp-migrate-egfx to move H.264 video onto the
                          #   reliable UDP tunnel. Input/audio/clipboard always ride
                          #   TCP. macOS-built but the protocol layer is
                          #   cross-platform. See
                          #   docs/rdp-udp-multitransport-feasibility.md.
--udp-migrate-egfx        # EXPERIMENTAL, opt-in (default OFF; requires
                          #   --enable-udp-multitransport). Migrate the EGFX (H.264)
                          #   channel onto the reliable UDP tunnel via MS-RDPEDYC
                          #   Soft-Sync (verified rendering on mstsc). Clean-link
                          #   optimal: under packet loss the reliable ordered tunnel
                          #   head-of-line-blocks like TCP, but an auto-recovery
                          #   WATCHDOG now detects the wedge (~3s of silent EGFX acks
                          #   while shipping) and de-migrates EGFX back to the TCP
                          #   DRDYNVC channel (one-way per session) so the session
                          #   keeps running instead of freezing-until-reconnect (audio
                          #   was always on TCP). Promoted 2026-06-28 from the
                          #   MACRDP_UDP_MIGRATE_EGFX env var (still works as a
                          #   fallback). macOS-built; protocol layer cross-platform.
                          #   With --enable-lossy-audio too, the client is offered a
                          #   second (reliable) tunnel for the video, next to the
                          #   lossy one for audio, and one Soft-Sync moves both; if
                          #   it isn't bound within 5 s, audio moves alone and the
                          #   video stays on TCP. MACRDP_UDP_SECOND_TUNNEL=0 (env)
                          #   turns the second tunnel off.
--adaptive-bitrate        # Opt-in (default OFF; ADAPTIVE_BITRATE=1 in config.env).
                          #   Congestion-responsive H.264 rate control on BOTH the UDP
                          #   tunnel AND the TCP path (only with H.264): an
                          #   AIMD controller reads the STANDING QUEUE DELAY — each
                          #   frame's ship→ack round trip minus the windowed-minimum
                          #   RTT, EWMA-smoothed — plus reliable-tunnel retransmits,
                          #   and live-adjusts the VideoToolbox bitrate within
                          #   [floor, --bitrate ceiling] — multiplicative-decrease
                          #   under sustained congestion, additive-increase when clear
                          #   (hysteresis + a 3-zone hold so single spikes don't pump
                          #   the bitrate). The signal is RTT-aware: a long-but-clean
                          #   pipe (VPN/ZeroTier at 200+ ms) reads as ~0 queue and
                          #   keeps FULL quality (the pre-2026-07-04 frame-count
                          #   signal misread RTT as congestion and oscillated); a
                          #   genuinely thin pipe reads as real queue and degrades
                          #   gracefully — including a no-ack distress fallback so a
                          #   fully choked client (acks silent) still registers.
                          #   Under congestion it also stretches the periodic IDR
                          #   (BOTH transports) to avoid injecting a big keyframe
                          #   into a congested pipe. So --bitrate is a CEILING, not a
                          #   fixed target: set it high (e.g. 8) and it backs off
                          #   only when the link strains.
                          #   P2b frame-rate floor: once bitrate is pinned at the floor
                          #   AND still congested (quality cuts exhausted), it caps the
                          #   effective fps (default 10) to shed packet load — on BOTH
                          #   transports, never to zero (the client needs trailing frames
                          #   to present/ack). Video degrades to choppy-but-steady-and-in-
                          #   sync instead of freezing; fps + bitrate recover when clear.
                          #   RTT-seeded start (2026-07-05): when the kernel-measured
                          #   TCP RTT at accept is >= MACRDP_ADAPTIVE_SEED_RTT_MS
                          #   (default 50; 0 disables), the encoder STARTS at
                          #   ceiling/3 (clamped to the floor) instead of the full
                          #   ceiling, so the first seconds don't overshoot a distant
                          #   pipe; the controller climbs back within seconds if the
                          #   link has headroom (long-but-fat links still reach full
                          #   quality). Fast/unknown links start at the ceiling.
                          #   The same threshold marks a fast link for the start-up
                          #   rule (2026-11-30): until the controller has enough
                          #   samples for a trend, a fast link backs off only above
                          #   the 400 ms ceiling, so the start-up keyframe burst
                          #   isn't read as congestion; slower or unmeasured links
                          #   keep the level rule (back off above 100 ms).
                          #   Tunables: MACRDP_UDP_ADAPTIVE_{FLOOR_BPS,INCREASE_BPS,
                          #   DECREASE,INTERVAL_MS,RETX_TOLERANCE},
                          #   MACRDP_ADAPTIVE_QUEUE_HIGH_MS (congestion threshold,
                          #   default 100 ms of standing queue; replaces the removed
                          #   MACRDP_{UDP,TCP}_ADAPTIVE_LAG_THRESHOLD),
                          #   MACRDP_ADAPTIVE_QUEUE_RISE_MS (default 20: the delay
                          #   only counts as congestion while it's GROWING by more
                          #   than this between ~0.9 s windows; a flat standing delay,
                          #   e.g. mstsc's ~120 ms video decode depth, doesn't),
                          #   MACRDP_ADAPTIVE_QUEUE_CEILING_MS (default 400: above
                          #   this it's congestion whatever the trend),
                          #   MACRDP_ADAPTIVE_EWMA_ALPHA, MACRDP_ADAPTIVE_FLOOR_FPS.
                          #   The RETX_TOLERANCE (default 2) is the per-interval
                          #   reliable-retransmit count tolerated before treating loss
                          #   as congestion — keeps sporadic wireless (WiFi)
                          #   retransmits from ratcheting the bitrate down (0 = any
                          #   retransmit counts, the old behaviour). macOS-only.
--enable-lossy-audio      # Opt-in (default OFF; ENABLE_LOSSY_AUDIO=1
                          #   in config.env). Implies --enable-udp-multitransport;
                          #   needs --enable-aac + H.264. Stream RDPSND audio
                          #   over a LOSSY UDP/DTLS tunnel instead of TCP — the loss-
                          #   resilient audio path. AAC Wave2 data rides a lossy
                          #   RDPEUDP flow (deliver-on-arrival, no retransmit) and
                          #   each datagram is sent TWICE (client DTLS anti-replay
                          #   dedups), so an independent-loss link of rate p drops a
                          #   payload only at p^2. Soak-verified smooth on mstsc at
                          #   5/10/15% loss where single-send glitches. Bridges the
                          #   MACRDP_UDP_{OFFER_FECL,LOSSY_DELIVERY,LOSSY_AUDIO,
                          #   LOSSY_AUDIO_DUP} env gates (still work standalone).
                          #   CAVEAT (2026-07-04): prefer LAN/WiFi. Over VPN/ZeroTier-
                          #   class overlays the UDP tunnel can wedge and mstsc's ~60s
                          #   dead-tunnel timeout resets the session. Tunnel-death
                          #   detection now bounds that: after MACRDP_UDP_TUNNEL_
                          #   DEAD_SECS (30) of inbound silence on a bound tunnel
                          #   whose session is still live (an ended session's
                          #   abandoned tunnel retires quietly, no cooldown),
                          #   audio falls back to TCP and multitransport offers are
                          #   suppressed for MACRDP_UDP_MT_COOLDOWN_SECS (600) — so
                          #   the reset reconnects as a stable plain-TCP session
                          #   (at most ONE reset instead of an endless cycle;
                          #   LIVE-VERIFIED 2026-07-04 on real mstsc/ZeroTier:
                          #   3x tunnel-DEAD at ~30s, audio kept playing, all
                          #   reconnects offer-SUPPRESSED plain TCP). And the offer
                          #   is now RTT-GATED at connect: links at/above
                          #   MACRDP_UDP_OFFER_MAX_RTT_MS (80; 0 disables) are never
                          #   offered UDP at all — they run plain TCP from the first
                          #   byte — so this flag is safe to leave on for a roaming
                          #   client. Plain TCP (both flags off) remains the
                          #   zero-risk config for overlay-only setups.
                          #   macOS-only.
--cert-dir PATH           # default ~/Library/Application Support/macrdp. Holds
                          #   the self-signed cert.pem/key.pem macrdp generates on
                          #   first run: named for this Mac (its host name, with and
                          #   without .local, plus localhost and the addresses it
                          #   had then), valid 10 years, and replaced on the next
                          #   start once expired. Self-signed, it only encrypts:
                          #   it can't prove the server is this Mac, so a client
                          #   asks you to trust it once. Compare the fingerprint
                          #   the client shows with `openssl x509 -in cert.pem
                          #   -noout -fingerprint -sha256`, or use --cert. Certs
                          #   generated before v0.12.0 name only localhost and
                          #   last until 4096; delete both files and restart to get
                          #   a new one (clients then ask to trust it again).
--cert PATH               # Operator-supplied TLS certificate (PEM; leaf first,
                          #   then any intermediate chain). Serve a real CA / ACME
                          #   / Let's Encrypt cert instead of the self-signed
                          #   default. MUST be given with --key. When set, macrdp
                          #   uses exactly these files and NEVER falls back to
                          #   self-signed — a missing/unreadable file is a hard
                          #   error. A cert change needs a restart (launchctl
                          #   kickstart -k). Config keys: TLS_CERT / TLS_KEY.
--key PATH                # Private key (PEM) for --cert. Must be chmod 600 and
                          #   readable by the macrdp user. Required with --cert.
--log-dir PATH            # Directory for the rotating log file (macrdp.log). If
                          #   unset: a rotating file in ~/Library/Logs when running
                          #   HEADLESS (stdout is not a TTY, e.g. under the
                          #   LaunchAgent), or stdout when interactive (cargo run).
                          #   The file is size-bounded — keeps macrdp.log + N
                          #   logrotate-style archives (macrdp.log.1, .2, …),
                          #   dropping the oldest. Tunables: MACRDP_LOG_MAX_BYTES
                          #   (default 10 MiB), MACRDP_LOG_MAX_FILES (default 5).
                          #   Config key: LOG_DIR.
--audit-file PATH         # Additionally write the security AUDIT events
                          #   (connection accept/reject/disconnect, with source
                          #   IP+port, reason, outcome) to PATH as one JSON object
                          #   per line, for a SIEM/SOC log collector (Vector /
                          #   Fluent Bit / rsyslog / Splunk UF) to tail + forward.
                          #   OFF by default; the human-readable audit lines still
                          #   appear in macrdp.log unchanged. Self-rotating
                          #   (MACRDP_AUDIT_LOG_MAX_BYTES / _MAX_FILES, same
                          #   defaults as the main log). MACRDP_AUDIT_JSON=1 enables
                          #   it at the default <log-dir>/macrdp-audit.log without
                          #   naming a file. AUDIT_LOG=1 (default) still gates
                          #   whether the events emit at all. Config key: AUDIT_FILE.
                          #   Schema + collector configs: docs/siem-forwarding.md.
--stats-endpoint          # Expose a READ-ONLY live-telemetry
                          #   endpoint that the menu-bar controller's Status pane
                          #   reads: current H.264 bitrate + ceiling, link RTT,
                          #   standing queue, fps, frames sent, session size. Writes
                          #   one JSON line per connect then closes — NO disk writes;
                          #   the snapshot is in-memory, updated in the encode path.
                          #   Default OFF; the runtime path is a byte-identical no-op
                          #   when off. Carries no client IP/hostname. A Unix socket,
                          #   ~/Library/Application Support/macrdp/stats.sock, mode
                          #   0600, answering this user only. Config key:
                          #   STATS_ENDPOINT. macOS-built; cross-platform.
--relay-socket            # Also accept connections from a relay on this Mac (a
                          #   tunnel or reverse proxy) through a private Unix socket,
                          #   ~/Library/Application Support/macrdp/relay.sock (mode
                          #   0600, this user only). Each connection must start with a
                          #   PROXY protocol v2 header naming the client; macrdp then
                          #   counts that address for the login lockout, the rate
                          #   limit and the audit log. TLS and NLA still run end to end
                          #   with the client. The TCP listener never reads a PROXY
                          #   header. Default OFF; with it off, startup is unchanged.
                          #   Config key: RELAY_SOCKET. Refused logons through the
                          #   relay are also capped across all addresses, since the
                          #   relay names them: MACRDP_RELAY_MAX_FAILURES (default 20,
                          #   0 = no cap) within MACRDP_RELAY_FAILURE_WINDOW_SECS
                          #   (default 3600), after which new relayed connections are
                          #   closed until the oldest refusal is that old. Direct
                          #   connections and open sessions are unaffected. Config
                          #   keys: RELAY_MAX_FAILURES, RELAY_FAILURE_WINDOW_SECS.
                          #   Setup and an HAProxy example: docs/relay-socket.md.
--no-network-autodetect   # Don't report network characteristics to the client (on by
                          #   default; NETWORK_AUTODETECT=0 in config.env). By default
                          #   macrdp uses IronRDP's AutoDetectManager (MS-RDPBCGR 2.2.14
                          #   auto-detect): an RTT probe each second once the session
                          #   runs, bandwidth measured from the first large picture
                          #   (and later large ones), and a Network Characteristics
                          #   Result at most once a second, the first as soon as the
                          #   client has answered, e.g. for the Windows
                          #   connection-quality dialog. Until 0.19.5 a 256 KiB burst
                          #   was also sent while the client logged in; it delayed the
                          #   first picture and is now off (clintcan/IronRDP#13). Without
                          #   them mstsc and Windows App can warn "Your network might
                          #   be slow" on a fast LAN. Only clients that open the MCS
                          #   message channel take part (mstsc and Windows App do).
                          #   The old opt-in flag --network-autodetect is still
                          #   accepted and does nothing. Idea from #235.
--config FILE             # Read every setting from a `key=value` file (the config.env
                          #   the controller writes) instead of from flags; every other
                          #   flag is then ignored. This is how the LaunchAgent starts
                          #   the signed binary. Keys: packaging/config.env.example; an
                          #   unknown key is logged as a warning.
--keychain                # Read the password from the Keychain (service `macrdp`,
                          #   account = the user) instead of prompting, so launchd can
                          #   start macrdp. Config key USE_KEYCHAIN, on by default in
                          #   config.env.
--allow-sleep             # Don't run `caffeinate`: keep the Mac's normal sleep and
                          #   auto-lock. Command line only.
--alt-tab-switch          # Also take Option+Tab (Alt+Tab from the client) as the app
                          #   switcher, beside Cmd+Tab; Option+Shift+Tab goes back. For
                          #   clients that forward Alt+Tab but not Win+Tab (mstsc
                          #   windowed). Off by default; ALT_TAB_SWITCH.
--alt-backtick-switch     # Also take Option+` as the window cycle, beside Cmd+`. Off by
                          #   default; ALT_BACKTICK_SWITCH.
--alt-space-spotlight     # Also take Option+Space as Spotlight, beside Cmd+Space (a Mac
                          #   client keeps Cmd+Space for itself). Off by default;
                          #   ALT_SPACE_SPOTLIGHT.
--app-switcher-hud        # Show an app-switcher panel during Cmd+Tab / Option+Tab, drawn
                          #   by a small helper process. A Tab press then moves only the
                          #   highlight, and the app switches on release. Off by
                          #   default; APP_SWITCHER_HUD.
--unminimize-on-switch    # Also restore minimized windows of the apps passed through
                          #   while Cmd+Tab is held. The app you release on is restored
                          #   either way. Off by default; UNMINIMIZE.
--no-mute-on-minimize     # Keep sending sound while the client is minimized. By
                          #   default it pauses, so mstsc doesn't play a backlog late
                          #   when restored. Command line only.
--h264-frames-in-flight N # H.264 frames in the encode/ship pipeline before capture
                          #   skips to the latest frame (default 2). Lower: snappier
                          #   under load, more skipped frames; 3-4 if video skips under
                          #   heavy motion. Command line only.
--keyframe-on-change      # Force an H.264 keyframe when much of the screen changes at
                          #   once, and briefly after a click. Off by default: the
                          #   periodic keyframe and --flush-frames already cover mstsc.
                          #   Command line only, with its thresholds:
                          #   --keyframe-change-pct (default 20, percent of the frame),
                          #   --keyframe-click-pct (default 5, after a click) and
                          #   --keyframe-click-window-ms (default 400).
--verbose                 # Debug-level logs from macrdp, IronRDP and rustls, including
                          #   lines that are filtered as noise otherwise. Command line
                          #   only; RUST_LOG works too.
```

Auth hardening (env-only, **on by default**). macrdp rate-limits and briefly
(escalating) locks out source IPs that hammer the port with connection attempts,
in front of the existing NLA/CredSSP gate, and writes a per-connection audit line.
**Loopback (`127.0.0.1`/`::1`) is exempt while macrdp listens only on loopback** (the
default `--bind`) **and `--relay-socket` is off**, so you can't lock yourself out locally.
Bound to another address, or with the relay socket on, a loopback address may stand for
a remote client (a local tunnel, or a relay naming 127.0.0.1), so it counts like any other. The
defaults are conservative; tune or disable via env (settable through `config.env`
— see the matching keys there — or the LaunchAgent plist `EnvironmentVariables`):
```
MACRDP_CONN_GUARD=1               # master switch (0/off = disable rate-limit + lockout)
MACRDP_AUDIT_LOG=1                # connection audit log (independent of the guard)
MACRDP_GUARD_RL_MAX=10            # max attempts per window per IP (0 = no rate-limit)
MACRDP_GUARD_RL_WINDOW_SECS=60    # rate-limit sliding window
MACRDP_GUARD_FAIL_THRESHOLD=5     # consecutive refused logons before lockout (0 = no lockout)
MACRDP_GUARD_FAILFAST_SECS=3      # audit label only: an unauthenticated connection that errored this fast is logged as a failure
MACRDP_GUARD_COOLDOWN_BASE_SECS=30  # first lockout length (doubles per extra failure)
MACRDP_GUARD_COOLDOWN_MAX_SECS=900  # lockout escalation cap (15 min)
MACRDP_GUARD_MAX_PENDING=3        # connections per address waiting for a login verdict at once (0 = no cap)
MACRDP_GUARD_EXEMPT_LOOPBACK=     # loopback bypasses the guard; default: only when BIND is loopback and --relay-socket is off
```
A connection that authenticates gives its rate-limit attempt back when it ends, so
only connections that never authenticate count toward `GUARD_RL_MAX`: a user who
reconnects often (a flaky link, switching devices) isn't limited, while password
guessing and port scans are. A refused connection is closed as soon as it's
accepted, which a client reports as the connection being reset. The limits are
per source address (per /64 for IPv6, since a host can use any address in its
/64), so clients behind one NAT share them. An address may also have at most
`GUARD_MAX_PENDING` connections waiting for a login verdict at once, so a few
stalled handshakes can't fill the server's eight takeover slots. Loopback
connections bypass the guard only when `BIND` is a loopback address: bound to
anything else, a local tunnel could make remote guesses look local.
The lockout **escalates and auto-expires** — duration `COOLDOWN_BASE << (failures −
threshold)`, capped at `COOLDOWN_MAX`. With the defaults it triggers at the 5th
consecutive failure and doubles from 30 s as the IP keeps failing past each cooldown:

| Consecutive failures | Lockout |
|---|---|
| 5 (threshold) | 30 s |
| 6 | 60 s |
| 7 | 120 s |
| 8 | 240 s |
| 9 | 480 s |
| 10+ | 900 s (capped) |

There is **no manual unlock** — each cooldown auto-expires, then the next attempt is
allowed through. Escalation requires *actually failing again after* each cooldown
clears (while locked out, attempts are rejected pre-handshake and don't count as new
failures). **A failure is a refused NLA (CredSSP) logon**, including one made while
another session is live (a takeover attempt), and **only an accepted logon resets the
IP to 0**. How an unauthenticated connection ends (cleanly, slowly, or before the logon
exchange) neither counts nor resets, so it can't be used to clear the count between
guesses; such connections still count toward the rate limit. A client that drops in
the middle of the logon exchange (possibly mstsc's first-connect certificate prompt)
counts as one refusal, which the next accepted logon clears. A client that
authenticated and *then* errored (mstsc's reconnect-blank, a flaky link) never counts.
`MACRDP_GUARD_FAILFAST_SECS` now only decides how an unauthenticated disconnect is
labelled in the audit log. Audit lines are tagged
`macrdp::audit`: `grep 'macrdp::audit' ~/Library/Logs/macrdp.log` shows
`event="accept|reject|disconnect"` with the source IP and (for rejects) the reason
and retry-after.

Health-check watchdog (env-only; **on by default when headless**). Detects a
**hung-but-alive** process — the tokio runtime deadlocked / all workers blocked —
and exits (code 70) so the LaunchAgent `KeepAlive` restarts a fresh one.
`KeepAlive` alone only restarts on an outright
crash, not a wedge; this closes that gap. It's armed on the long-lived
launchd-watched serve process and **skipped**, by default, **interactively**
(stdout is a TTY,
e.g. `cargo run` — a false bounce there would just kill a dev session, and nothing
would restart it). Defaults are conservative — a wedge must persist ~90 s before a
bounce, so load spikes never trip it. Tune / force / disable via env (or the
matching `config.env` keys):
```
MACRDP_HEALTHCHECK=1                 # force on (even interactive); 0/off = disable
MACRDP_HEALTHCHECK_INTERVAL_SECS=15  # delay between liveness probes
MACRDP_HEALTHCHECK_TIMEOUT_SECS=30   # max time a probe may take before it's a miss
MACRDP_HEALTHCHECK_FAILURES=2        # consecutive misses before the process exits
```
The mechanism: a dedicated OS thread (not a tokio task, so it keeps ticking even
when the runtime it watches is wedged) submits a trivial probe onto the runtime
each interval and waits `TIMEOUT_SECS` for it to run; a deadlocked runtime never
runs it. That probe only covers the worker threads: the RDP server itself (accept
loop, client loops, input handler, capture) runs on the **main thread**, so a call
there that never returns stopped every session while the probe kept passing (the
likely cause of a two-hour freeze on 2026-12-16; no stack sample was taken then).
A heartbeat beside the server future now stamps the time every second, and a stamp
older than `TIMEOUT_SECS` (at least 30 s) counts as a miss too (`the RDP server
thread hasn't run for this long`). It shows the thread is running, not that the
server makes progress: a server waiting forever on something that never comes isn't
caught. Long but legitimate work on that thread counts too: with several displays
whose re-mode helpers each run into their 15 s limit, a reconnect can trip it. Before exiting, the watchdog
saves a 3-second stack sample to `~/Library/Logs/macrdp-stall-<unix time>.txt`
(the newest 5 are kept), which shows the call that was stuck. A bounce logs
`health-check watchdog: wedged across consecutive checks …` before exiting.

Startup password failures (#266). The server reads and checks the account
password before any other setup (sleep blocker, virtual display, helpers). If
there is no usable password, or the check rejects it, a **headless** server
(launchd) does not exit, since `KeepAlive` would restart it about every 10 s and
each restart would be another failed login against the Mac account. Instead it
logs `cannot start: no valid password for this Mac account …` once, writes
`auth-status` next to `config.env` (line 1 `no-password` or `wrong-password`,
line 2 the account), and waits. Every 30 s it re-reads the Keychain or password
file without an account check, and checks again only when the stored password
has changed, so a Keychain that unlocks later or an entry fixed in Keychain
Access recovers on its own (log: `the stored password changed — checking it
again`). The menu-bar controller shows "waiting for a valid password" with
**Re-enter Password…**, which checks the new password before saving it and
restarts the server. An **interactive** run (stdout a TTY)
exits with the error as before. Override with
`MACRDP_PARK_ON_AUTH_FAILURE=1` (always wait) or `0` (always exit).

Blank recovery + auto-reconnect (env-tunable, **settable through `config.env`**
— the matching keys are the same names minus the `MACRDP_` prefix, e.g.
`BLANK_RECOVERY=0`; on by default with H.264).
The mstsc reconnect-blank auto-heal now **reactivates the RDP core in place** —
on a detected blank the server sends a bare Deactivation–Reactivation (Server
Deactivate All → new Demand Active) that preserves the EGFX channel/surface, and
mstsc re-maps its retained surface and presents again with NO disconnect
(live-verified: 5/5 blanks healed EDR=0 → presenting in ~1-2 s, zero drops). This
is the default first action; a drop is the fallback only if the reactivation ever
fails to heal. Detection is link-aware (RTT-gated) and has a wall-clock fast-path
so a static blank heals in ~4 s (see the blank-recovery notes in
`docs/known-quirks.md`):
```
MACRDP_BLANK_RECOVERY=1                # 0 disables the detector entirely
MACRDP_BLANK_RECOVERY_REACTIVATE=1     # 1 = reactivate-in-place (heals mstsc); 0 = fall back to drop
MACRDP_BLANK_RECOVERY_MAX_RTT_MS=80    # withhold recovery at/above this link RTT (0 = no gate)
MACRDP_BLANK_RECOVERY_MIN_QOE=24       # all-zero QoE reports for the count path (~3 s of active decode) — never/barely-presented sessions only; an ESTABLISHED session uses ESTABLISHED_MIN_QOE instead
MACRDP_BLANK_RECOVERY_MIN_RENDER_REPORTS=3  # CONSECUTIVE nonzero decode+render reports that count as "presenting" and disarm the detector (a shorter blip doesn't, and a lapse back to zero re-arms it); for a client whose newest EGFX version is V10.6 or older (mstsc), this many nonzero reports IN TOTAL before any recovery attempt latch the detector off for the connection (Windows 10 mstsc mixes zero reports into healthy ones); other clients need them in a row
MACRDP_BLANK_RECOVERY_ESTABLISHED_REPORTS=40  # nonzero reports (~5 s) that mark a session ESTABLISHED/healthy; above this a relapse needs the long window below, not the aggressive MIN_QOE
MACRDP_BLANK_RECOVERY_ESTABLISHED_MIN_QOE=160  # all-zero reports (~20 s at the active cadence) required to recover an ESTABLISHED session — tolerates the brief zero-EDR windows a healthy client produces (a shorter window dropped a working 12-min session)
MACRDP_BLANK_RECOVERY_ESTABLISHED_MAX_WAIT_MS=30000  # wall-clock companion to the above: an established session is also declared blank once NOTHING nonzero has arrived for this long (with the report floor below) — bounds recovery on a STATIC blank, where QoE trickles at ~0.3/s and the 160-report count alone would take ~9 min
MACRDP_BLANK_RECOVERY_ESTABLISHED_WALL_REPORTS=16  # consecutive zeros the wall-clock branch needs — proves the client is still decoding, so an IDLE session (no frames, no QoE at all) never trips it
MACRDP_BLANK_RECOVERY_MAX_WAIT_MS=4000 # wall-clock fast-path: fire after this on a static blank (never-established sessions, and only before the first recovery attempt)
MACRDP_BLANK_RECOVERY_MIN_WALL_REPORTS=1  # min all-zero reports the fast-path needs (rules out QoE-less clients); for mstsc (EGFX V10.6 or older), a connection that has reported any nonzero time also needs 16 zeros in a row and 6 s (RTT-scaled) since its last nonzero report
MACRDP_BLANK_RECOVERY_HEAL_CONFIRM_MS=8000  # post-attempt heal-confirmation deadline (0 disables): once a recovery attempt has run, the session must show a SUSTAINED nonzero-EDR run within this long or the next attempt (the fallback drop) fires — on total-silence evidence (Windows App for macOS starved the consecutive-zero paths for 12+ s live, 2026-07-23); the interleaved-phantom case is the zero burst below
MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS=3  # after a recovery attempt, escalate (the fallback drop) when this many zero-EDR reports arrive within the window below — a density rule, so a healed session's lone clock-tick zero (~1/min on a static desktop) never drops it; and only while zeros are at least half of the reports since the attempt; not applied once the session is ESTABLISHED (see ESTABLISHED_REPORTS), which uses the slower established-tier checks (1..=32)
MACRDP_BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS=10000  # the window for the above (0 disables the zero-burst arm)
MACRDP_BLANK_RECOVERY_ARM_MS=3000      # skip the connect-time churn window
MACRDP_BLANK_RECOVERY_RETRY_MS=4000    # spacing between attempts
MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS=1   # forced to >=2 when REACTIVATE=1 so the fallback drop can fire
MACRDP_BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS=3  # reconnect-storm guard (0 = uncapped; only the drop fallback counts)
MACRDP_AUTO_RECONNECT=1                # 0 = don't provision the auto-reconnect cookie (only the drop fallback needs it)
MACRDP_EGFX_LEGACY_HOLD_MS=3000        # hold legacy bitmap updates on a new connection until EGFX is ready, at most this long (0 = off); Windows 10 mstsc freezes on a legacy picture sent just before EGFX
MACRDP_VT_REALTIME=1                   # 0 = VideoToolbox real-time mode off: on a quiet Mac a third to half less encode latency (M5, 3024x1898 typing p50 18 -> 12 ms), but up to 4x the latency and 7x the dropped frames with every core busy; measure with `cargo test --bin macrdp vt_realtime_ab -- --ignored --nocapture`
```

Testing against the server:
```bash
# FreeRDP — easiest to script and get verbose logs from.
xfreerdp /v:127.0.0.1:3390 /u:$USER /cert:ignore /log-level:DEBUG

# Microsoft Remote Desktop / Windows App.app — closest to real-user UX.
# Windows mstsc: just enter the computer and click Connect — NLA/CredSSP
# is enabled, mstsc will prompt for credentials in its own dialog.
# Expect one "Broken pipe" error in the log on the first attempt: that's
# mstsc's cert-trust prompt closing and reopening the socket. The next
# attempt succeeds.
```

When iterating on the capture/encode path, prefer FreeRDP with `/log-level:DEBUG` — its PDU traces are far more useful than mstsc's silent failures.

To decrypt a Wireshark capture of a session, run macrdp with `SSLKEYLOGFILE=/path/to/keylog.txt`
and point Wireshark at that file (Preferences → Protocols → TLS → "(Pre)-Master-Secret log
filename"). Covers the TCP RDP connection and the reliable-UDP multitransport flow (rustls);
the lossy flow's DTLS is not covered. macrdp warns loudly at startup while the var is set —
session keys on disk break the capture's confidentiality, so use it only for protocol debugging.

Deploying a change to the installed bundle (the LaunchAgent runs
`/Applications/macrdp.app`, never `target/release`):
```bash
# Don't reinstall over a live session; a restart drops it.
# An `accept` with no later `disconnect` means a client is connected.
grep -E 'event="(accept|disconnect)"' ~/Library/Logs/macrdp.log | tail -5

# Rebuild + install in one step. With the macrdp-dev cert, TCC grants survive.
packaging/make-app.sh

# Confirm the INSTALLED binary contains the change (pick a log string the change adds).
strings /Applications/macrdp.app/Contents/MacOS/macrdp | grep -c '<new log string>'

launchctl kickstart -k gui/$(id -u)/com.clintcan.macrdp
tail -f ~/Library/Logs/macrdp.log   # watch the new behaviour actually fire
```
To compare the installed binary with a build, use the staged signed copy at
`target/macrdp.app/Contents/MacOS/macrdp`. The installed binary is signed and
`target/release/macrdp` isn't, so their hashes never match.

To see what a `config.env` actually resolves to, add a throwaway `#[cfg(test)]` test
that calls `args_from_config(&path)` and prints the fields. One `cargo test` run
settles it, which is faster than reading logs. `EXTRA_FLAGS` is appended after every
dedicated key: an on/off flag there silently overrides its key, a duplicated valued flag
takes the `EXTRA_FLAGS` value (before 0.19.3 it stopped startup), and `BITRATE` and
`CURSOR_SCALE` always win (see packaging/README.md).
