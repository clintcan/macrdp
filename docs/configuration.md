# Configuration & CLI reference

Every flag macrdp accepts, the auth-hardening environment variables, headless
mode, and a set of ready-to-run examples. For the LaunchAgent / `config.env`
packaging side, see [../packaging/README.md](../packaging/README.md).

## Full flag reference

```
--bind 0.0.0.0:3390       Listen address (3390 by default; 3389 needs root)
--username NAME           Defaults to $USER
--password PASS           Skip the interactive prompt (visible in `ps`)
--password-file PATH      Read the password from a file (mode 600, owned by
                          you, no ACL; otherwise refused). Not visible in `ps`.
                          One trailing newline is stripped. Config key
                          PASSWORD_FILE (set USE_KEYCHAIN=0 with it; a
                          config.env made by the menu-bar app has
                          USE_KEYCHAIN=1, so change it to 0)
--skip-auth               Bypass PAM (testing only)
--keychain                Read password from macOS Keychain (service=macrdp)
-v, --verbose             Show all the noisy logs the default filter hides
--allow-sleep             Let the Mac sleep / auto-lock normally (default
                          is to spawn `caffeinate` so an idle Mac doesn't
                          drop the connection mid-session)
--width / --height        Override the mirror size or supply the required
                          fallback dimensions for --virtual-display.
--hidpi                   Capture the primary display at backing (Retina) pixel
                          resolution instead of logical points (e.g. 3024×1964
                          vs 1512×982) for crisp native pixels. ~4× the pixels;
                          best with H.264. Ignored with --width/--height
                          or --virtual-display. See [video.md](video.md). macOS-only.
--no-client-resolution    Ignore both initial and live client size requests.
                          By default macrdp follows the client when mirroring
                          without --width/--height/--hidpi and when serving a
                          virtual display. Use this flag to keep the mirror at
                          its native or configured size or the virtual display
                          at --width × --height and let the client scale.
--stretch                 On the auto-size path, stretch the Mac screen to fill
                          the client frame. By default, when the client's
                          resolution has a different aspect ratio than the Mac,
                          macrdp preserves the Mac's aspect ratio with black bars
                          (letterbox/pillarbox) and maps mouse input into the
                          centered picture. Pass this for the old fill-and-distort
                          behavior. No effect with --width/--height or at a
                          matching aspect ratio. See [video.md](video.md).
--max-client-size WxH     Cap the resolution a client can request on the
                          auto-adopt path (e.g. 2560x1440). A request above the
                          cap is clamped per-dimension and the session is served
                          at the clamped size. Default 4096x2304: a larger
                          H.264 frame is above level 5.2, or wider/taller than
                          mstsc shows (4096).
                          Each dimension must be in [200, 8192]. Applies to
                          virtual displays too. Ignored with --no-client-resolution
                          or when --width/--height/--hidpi pin the mirror size.
                          Config key: MAX_CLIENT_SIZE.
--unminimize-on-switch    On Cmd+Tab, un-minimize the target app's window (bring
                          it back from the Dock) instead of just activating the
                          app. Off by default (matches native macOS, which leaves
                          a minimized window minimized). macOS-only.
--alt-tab-switch          Also accept Option+Tab (Alt+Tab from the client) as an
                          app-switch trigger, in addition to Cmd+Tab. Off by
                          default. For clients/configs that forward Alt+Tab but
                          gate Win+Tab (e.g. mstsc's "Apply Windows key
                          combinations" when windowed). Option+Shift+Tab cycles
                          backward. macOS-only.
--alt-backtick-switch     Also accept Option+` (Alt+` from the client) as a
                          window-cycle trigger for the current app, in addition
                          to Cmd+`. Off by default. The Option+Tab analogue of
                          --alt-tab-switch, for clients that forward Alt+` but
                          gate Win-key combos. Option+Shift+` cycles backward.
                          macOS-only.
--alt-q-quit              Deliver Option+Q (Alt+Q from the client) as Cmd+Q, so
                          a Windows client can quit the focused app without the
                          Windows key. Off by default (Option+Q then reaches
                          apps as a normal key). Plain Option only —
                          Option+Shift+Q is NOT sent as Cmd+Shift+Q (log out).
                          macOS-only.
--alt-space-spotlight     Also accept Option+Space (Alt+Space from the client)
                          as the Spotlight trigger, in addition to Cmd+Space.
                          Off by default. For macOS clients, whose own Spotlight
                          takes Cmd+Space first. macOS-only.
--app-switcher-hud        Show a visual app-switcher overlay (icon row, like
                          macOS's native Cmd+Tab) on the remote during Cmd+Tab /
                          Option+Tab. Off by default. macrdp spawns a small helper
                          that draws a real on-screen panel, which ScreenCaptureKit
                          captures — so the client sees it. The switch behaves the
                          same with or without it. macOS-only.
--map-ctrl-to-cmd         Remap Windows editing shortcuts from Ctrl to Cmd so
                          Windows muscle memory works on macOS: Ctrl+C/V/X/A/Z/S/
                          F/N/T/W/O/P/R/G (and Shift variants, e.g. Ctrl+Shift+Z =
                          redo) fire as the Cmd equivalent. Off by default (then
                          Ctrl reaches remote apps unchanged, so macOS shortcuts
                          need the client's Win/Super key). Cmd+Q is never produced
                          (Q excluded); nav keys untouched. Always suppressed when a
                          terminal is frontmost so Ctrl+C stays SIGINT. macOS-only.
--no-remap-apps LIST      Comma-separated bundle ids where --map-ctrl-to-cmd is
                          suppressed, on top of the built-in terminal list. For
                          apps with an embedded terminal that can't be auto-detected
                          (front app is the IDE, not a TTY), e.g.
                          --no-remap-apps com.microsoft.VSCode. macOS-only.
--reverse-scroll          Reverse the mouse-wheel direction (vertical and
                          horizontal) for the remote session. For a Mac with
                          natural scrolling on: macOS applies it to macrdp's
                          scroll events too, and a local tool that un-reverses
                          the physical wheel (LinearMouse etc.) doesn't see
                          them. Off by default. macOS-only.
--enable-mac-pointer-moves  Send the Mac pointer position to the client when the
                          pointer moves on the Mac (a local mouse or trackpad,
                          an app that warps it), not by the client's input.
                          Off by default: tested with mstsc only. macOS-only.
--keyboard-layout SPEC    Force a keyboard layout for non-US clients instead of
                          auto-detecting it from the client. By default the
                          layout is auto-detected from the client's announced
                          KLID (US/unknown keep the positional keycode path);
                          pass a name (`french`, `de`, `azerty`), a Windows KLID
                          (`0x040C`), or a macOS input-source id to force one, or
                          `none` to disable translation. Keys are translated via
                          UCKeyTranslate and posted as Unicode; the Mac's own
                          input source is untouched. macOS-only.
--fps N                   Frame rate cap (default 60, or 15 with --no-h264
                          — see [video.md](video.md) for why H.264 wants the higher rate)
--no-h264                 Send legacy bitmaps only. By default the display is
                          H.264 over EGFX (AVC420), hardware-encoded via
                          VideoToolbox, and clients that don't negotiate H.264
                          get legacy bitmaps. Config key: ENABLE_H264=0.
                          --enable-h264 is still accepted and does nothing.
                          See [video.md](video.md).
--bitrate N               Target H.264 bitrate in Mbps (default 6; only with
                          H.264). Raise it (8–12) for sharper detail if
                          you have bandwidth headroom. With --adaptive-bitrate it
                          is the ceiling, not a fixed target. Config key: BITRATE
                          (the menu-bar controller's Media section sets it).
--keyframe-interval SECS  H.264 periodic keyframe (IDR) interval in seconds
                          (default 2; only with H.264). Safety net for
                          transient decode glitches; fractional values OK.
--keyframe-on-change      Force on-change H.264 keyframes (OFF by default; only
                          with H.264): an IDR on large changes (window-
                          to-front, scroll, app launch) and briefly after a click.
                          The periodic interval + flush-burst already cover this,
                          so enable it only if big updates lag. See [video.md](video.md).
--flush-frames N          Trailing frames re-sent after each change to drain
                          mstsc's presentation buffer (default 4; only with
                          H.264). Stops the last keystroke before a pause
                          lagging until the next keyframe. 0 disables. See [video.md](video.md).
--no-lossless-text        Do not send text losslessly (default ON; only with
                          H.264). Each H.264 frame updates only the
                          32-pixel tiles that changed, and 200 ms after the screen
                          stops changing the changed tiles with few colors (text,
                          UI) are sent again with ClearCodec, which is lossless:
                          H.264 4:2:0 blurs colored text. Costs a burst of data and
                          some CPU after each change. Single-monitor sessions only;
                          off with --capture-nv12. Config: LOSSLESS_TEXT=0.
                          See [video.md](video.md).
--enable-aac              Compress system audio as AAC-LC over RDPSND
                          (WAVE_FORMAT_AAC_MS) instead of raw PCM — ~11x less
                          audio bandwidth. Clients that don't decode AAC fall
                          back to PCM automatically. Off by default (adds
                          ~40–50 ms latency). macOS-only. See [audio.md](audio.md).
--aac-bitrate BPS         AAC target bitrate in bits/sec (default 128000; only
                          with --enable-aac). 96000 saves the most bandwidth,
                          192000 is near-transparent.
--no-lazy-paste           Opt out of lazy Windows→Mac file paste (default ON).
                          With lazy, temp files are pre-sized but empty when the
                          copy lands and stream bytes only on Cmd-V, with macOS's
                          native "Preparing to paste" progress dialog. Pass this
                          to fall back to the eager path (downloads everything
                          on copy, auto-fires Cmd-V into Finder when done).
                          See [file-copy.md](file-copy.md).
--no-rich-clipboard       Copy plain text and images only. By default formatted
                          text also crosses the clipboard in both directions
                          (Word, Outlook or a browser <-> Mail, Notes, Pages),
                          at the cost of fetching the formatted version as well
                          on every Windows copy. Config key: RICH_CLIPBOARD=0.
--enable-drive-redirection  Let the connecting client redirect its local
                          drive(s) (mstsc: Local Resources → Drives; FreeRDP:
                          /drive:NAME,PATH); the Mac mounts each as a real
                          read-write volume in Finder (in-process NFS + built-in
                          mount_nfs, no root/kext/FUSE). Off by default. See
                          [drive-redirection.md](drive-redirection.md). macOS-only.
--enable-smartcard-redirection  Let the connecting client redirect its
                          smart-card reader (mstsc: Local Resources → More →
                          Smart cards; FreeRDP: /smartcard) so macOS apps can use
                          the card through it (MS-RDPESC). Off by default.
                          Requires installing the PC/SC IFD handler once + a USB
                          trigger device — see [smart-card-redirection.md](smart-card-redirection.md).
                          macOS-only.
--enable-usb-redirection  EXPERIMENTAL. Let the connecting client redirect a
                          physical USB device; macrdp presents it as a REAL local
                          device — e.g. a redirected flash drive mounts in Finder.
                          Off by default. The client must opt in too. mstsc gates
                          this behind Group Policy: enable "Allow RDP redirection of
                          other supported RemoteFX USB devices from this computer"
                          (Computer Config → Admin Templates → Windows Components →
                          Remote Desktop Services → Remote Desktop Connection Client →
                          RemoteFX USB Device Redirection) and reboot — only then does
                          the device show under Local Resources → More → USB. FreeRDP:
                          /usb:... (no policy needed). Generic USB redirection
                          (MS-RDPEUSB) via a user-space virtual USB host controller,
                          so it needs the entitled signed+provisioned build (a plain
                          build no-ops). Mass storage is verified; other device
                          classes are untested. macOS-only. See
                          [usb-redirection-feasibility.md](usb-redirection-feasibility.md).
--enable-camera-redirection  Let the connecting client redirect its WEBCAM; macrdp
                          presents it as a REAL macOS camera — "macrdp Camera"
                          appears in Photo Booth / Zoom / FaceTime / Teams showing
                          the client's live video. Off by default (and the default
                          runtime path is byte-identical when off). **For a webcam,
                          use this rather than --enable-usb-redirection** — mstsc
                          routes webcams over this channel (MS-RDPECAM) and refuses
                          the raw-USB reads the USB path would need.
                          The client must opt in too: mstsc = Local Resources → More
                          → "Video capturing devices", ticked BEFORE connecting.
                          REQUIRES the "macrdp Camera" system extension to be
                          installed + activated ONCE — it ships inside
                          macrdpController.app; open the controller and choose
                          "Enable macrdp Camera…", then approve it in System Settings
                          → General → Login Items & Extensions → Camera Extensions.
                          That needs the signed + notarized build (the entitlement is
                          self-serviceable — no Apple approval). Without the
                          extension macrdp still negotiates and decodes; it just has
                          no camera to feed. Pipeline: H.264 over the RDCamera DVC →
                          VideoToolbox decode → CoreMediaIO sink (zero-copy).
                          For debugging, `CAMERA_DUMP=1` in config.env (env
                          `MACRDP_CAMERA_DUMP=1`) additionally writes the raw H.264
                          stream (~10 MiB cap) + the first few decoded frames as PNG
                          to $TMPDIR and logs average luma; off by default.
                          macOS-only. See
                          [camera-extension-setup.md](camera-extension-setup.md).
--enable-microphone-redirection  EXPERIMENTAL. Let the connecting client redirect
                          its MICROPHONE; macrdp presents it as a real macOS input
                          device — "macrdp Microphone" appears in System Settings →
                          Sound → Input and in Zoom / FaceTime / QuickTime / Teams,
                          carrying the client's live audio. Off by default (and the
                          default runtime path is byte-identical when off).
                          The client must opt in too: mstsc = Local Resources →
                          Remote audio → Settings → "Record from this computer";
                          FreeRDP = /microphone.
                          REQUIRES the "macrdp Microphone" driver to be installed
                          ONCE — macrdp.app bundles it; open the controller →
                          Settings → Media → Microphone → "Install macrdp
                          Microphone…" (one admin prompt; Core Audio restarts,
                          briefly interrupting sound). The same place updates or
                          removes it. Without the driver macrdp still receives the
                          audio; it just has no device to feed.
                          Privacy: other user accounts on this Mac can listen to the
                          mic while a session is streaming (they cannot inject
                          audio, and nothing is kept after the session ends).
                          44.1 kHz only for now (16-bit PCM) — mstsc offers it; a
                          client that can't gets no mic (macrdp logs why).
                          For debugging, `MIC_DUMP=1` in config.env (env
                          `MACRDP_MIC_DUMP=1`) writes the received audio to a WAV
                          file under $TMPDIR instead of feeding the device.
                          macOS-only.
--no-mute-on-minimize     Opt out of muting audio while the client window is
                          minimized (default ON). When the client sends the
                          standard `SuppressOutput` PDU on minimize, the server
                          stops emitting Wave PDUs so the client's audio queue
                          drains naturally; on refocus, audio resumes in sync
                          with the freshly IDR'd video. Pass this to keep audio
                          flowing through a minimize (preserves "minimized
                          YouTube keeps playing on the Mac speakers") at the
                          cost of accepting that drift on refocus. See [audio.md](audio.md).
--cert-dir PATH           Persisted self-signed TLS cert (default ~/Library/Application Support/macrdp)
--cert PATH / --key PATH  Operator-supplied TLS cert + key (PEM) — serve a real CA / ACME /
                          Let's Encrypt cert instead of self-signed. Both required; no
                          silent self-sign fallback. Config: TLS_CERT / TLS_KEY.
--log-dir PATH            Directory for the rotating log file (macrdp.log + N
                          logrotate-style archives). Defaults to ~/Library/Logs when
                          headless (e.g. under the LaunchAgent), or stdout when
                          interactive. Size-bounded; see MACRDP_LOG_MAX_BYTES /
                          MACRDP_LOG_MAX_FILES below. Config: LOG_DIR.
--audit-file PATH         Additionally write the security audit events (connection
                          accept/reject/auth/disconnect) to PATH as JSON lines for a
                          SIEM/SOC log collector. OFF by default; audit lines still
                          appear in macrdp.log. Self-rotating. MACRDP_AUDIT_JSON=1
                          enables it at the default <log-dir>/macrdp-audit.log.
                          Config: AUDIT_FILE. See docs/siem-forwarding.md.
--virtual-display         Attach a display after authentication and release
                          it on disconnect. Requires --width and --height.
--make-primary            Give the virtual display the menu bar while connected.
                          For automatic window gathering too, use
                          --main-display-while-connected instead.
--detach-primary          While a client is connected, disable every physical
                          display (backlights off, no menu bar). Restored on
                          disconnect / exit. Only with --virtual-display.
--capture-primary         Alternative to --detach-primary: exclusive
                          CGDisplayCapture of every physical display, then
                          gamma-clamp to black. Panels stay backlit but render
                          solid black. Use when --detach-primary doesn't
                          actually blank the panel on your hardware. Mutually
                          exclusive with --detach-primary. Only with
                          --virtual-display.
                          ⚠ SECURITY: while this is engaged the Mac CANNOT BE
                          LOCKED — Apple menu > Lock Screen silently does nothing
                          (loginwindow can't draw onto a CGDisplayCaptured
                          display). The black panel is gamma trickery, not a lock,
                          and reverts to a live unlocked desktop if macrdp exits.
                          Treat the machine as physically unsecured while a
                          session is engaged. Experimentally confirmed; see
                          known-quirks.md.
--enable-udp-multitransport  Opt-in. Offer RDP UDP multitransport
                          (MS-RDPEMT over reliable RDPEUDP) and bind a UDP
                          listener on the same address/port as TCP. On its own,
                          EGFX still rides TCP (a proven safe spike) — add
                          --udp-migrate-egfx to move the video. Input/audio/
                          clipboard always ride TCP. As far as is known, the
                          first OSS RDP *server* with a working UDP data path.
                          Off by default.
--udp-migrate-egfx        EXPERIMENTAL, opt-in (needs --enable-udp-multitransport).
                          Migrate the H.264/EGFX video channel onto the reliable
                          UDP tunnel via MS-RDPEDYC Soft-Sync (verified on mstsc).
                          Clean-link optimal: the reliable tunnel is an ordered
                          stream, so under packet loss it head-of-line-blocks
                          like TCP — but an auto-recovery watchdog de-migrates
                          EGFX back to TCP on a wedge (no more freeze-until-
                          reconnect; audio always rode TCP). Off by default.
                          With --enable-lossy-audio too, a second (reliable)
                          tunnel carries the video next to the lossy one for
                          audio (MACRDP_UDP_SECOND_TUNNEL=0 turns it off).
--adaptive-bitrate        Opt-in. Congestion-responsive H.264 rate control on
                          both the UDP tunnel and the TCP path (only with
                          H.264): an AIMD controller reads the client's
                          frame-ack lag (EWMA-smoothed) + retransmits and live-
                          adjusts the encoder bitrate within [floor, --bitrate
                          ceiling] — backs off under congestion, climbs back when
                          clear. So --bitrate becomes a ceiling, not a fixed
                          target: set it high (e.g. 8) and let it adapt. Off by
                          default.
--enable-lossy-audio      Opt-in (implies --enable-udp-multitransport;
                          needs --enable-aac + H.264). Stream RDPSND audio
                          over a LOSSY UDP/DTLS tunnel instead of TCP — the loss-
                          resilient audio path. AAC Wave2 data rides a lossy
                          RDPEUDP flow (deliver-on-arrival, no retransmit) and each
                          datagram is sent TWICE (the client's DTLS anti-replay
                          dedups), so an independent-loss link of rate p drops a
                          payload only at p^2. Verified smooth on mstsc at
                          5/10/15% loss where single-send glitches. Off by default.
--stats-endpoint          Expose a READ-ONLY live-telemetry
                          endpoint the menu-bar controller's Status pane reads:
                          current H.264 bitrate + ceiling, link RTT, standing
                          queue, fps, frames sent, session size. One JSON line per
                          connect, then closes — NO disk writes (the snapshot is
                          in-memory, updated in the encode path). Default OFF; the
                          runtime path is a byte-identical no-op when off. Carries
                          no client IP/hostname. A Unix socket next to config.env
                          (stats.sock, mode 0600, this user only).
                          Config key: STATS_ENDPOINT.
```

`RUST_LOG=debug` for verbose logging. Under `RUST_LOG`, `rustls=error` is added unless the value
names `rustls` (mstsc sends the server IP as SNI, and rustls warns about it on each connect). An
invalid `RUST_LOG` is not used: macrdp logs a warning at start and uses the default filter.

### Auth hardening (environment variables, on by default)

In front of the NLA/CredSSP gate, macrdp rate-limits and (briefly, escalating) locks out
source IPs that hammer the port, and writes a per-connection audit line. **Loopback
(`127.0.0.1`/`::1`) is always exempt**, so this only bites when `--bind` exposes the server
to other hosts — you can't lock yourself out locally. The defaults are conservative; these
are env-only (no CLI flags) and can be set via `config.env` (the matching keys are shown) or
the LaunchAgent plist's `EnvironmentVariables`:

```
MACRDP_CONN_GUARD=1               # master switch (0/off = disable rate-limit + lockout)   [config.env: CONN_GUARD]
MACRDP_AUDIT_LOG=1                # connection audit log (independent of the guard)          [AUDIT_LOG]
MACRDP_GUARD_RL_MAX=10            # max attempts per window per IP (0 = no rate-limit)        [GUARD_RL_MAX]
MACRDP_GUARD_RL_WINDOW_SECS=60    # rate-limit sliding window                                 [GUARD_RL_WINDOW_SECS]
MACRDP_GUARD_FAIL_THRESHOLD=5     # consecutive refused logons before lockout (0 = no lockout) [GUARD_FAIL_THRESHOLD]
MACRDP_GUARD_FAILFAST_SECS=3      # audit label only: unauthenticated errors this fast log as failures  [GUARD_FAILFAST_SECS]
MACRDP_GUARD_COOLDOWN_BASE_SECS=30  # first lockout length, doubles per extra failure          [GUARD_COOLDOWN_BASE_SECS]
MACRDP_GUARD_COOLDOWN_MAX_SECS=900  # lockout escalation cap (15 min)                          [GUARD_COOLDOWN_MAX_SECS]
MACRDP_GUARD_MAX_PENDING=3        # connections per address awaiting a login verdict (0 = no cap)  [GUARD_MAX_PENDING]
MACRDP_GUARD_EXEMPT_LOOPBACK=     # loopback bypasses the guard; default: only when BIND is loopback  [GUARD_EXEMPT_LOOPBACK]
```

The lockout **escalates and auto-expires** (no manual unlock): with the defaults it triggers
at the 5th consecutive failure, then 30s → 60 → 120 → 240 → 480 → 900s (cap) as the IP keeps
failing past each cooldown. A failure is a **refused NLA logon** (including a takeover
attempt while another session is live), and **only an accepted logon resets that IP to 0**;
how an unauthenticated connection ends neither counts nor resets. A client that authenticated
and then errored (mstsc reconnect-blank, flaky link) never counts. Audit lines are
tagged `macrdp::audit`: `grep 'macrdp::audit' ~/Library/Logs/macrdp.log` shows
`event="accept|reject|auth|disconnect"` with `src_ip`/`src_port`, and (for rejects) the reason
and retry-after. The `auth` event is the explicit CredSSP/NLA login verdict
(`outcome="success"` or `"did_not_complete"` + a `reason`), emitted once per connection when
authentication resolves (single-process path). **Upgrade note:** these human-readable audit fields were renamed for a stable
schema — `ip`→`src_ip`, `port`→`src_port`, plus new `schema_version`/`macrdp_version`/`host` —
so re-point any parser you run against the `macrdp.log` audit lines (the structured JSON stream
below is the intended parse target going forward).

**For a SIEM/SOC**, point `--audit-file` (or `MACRDP_AUDIT_JSON=1`) at a dedicated file to
get those same audit events as structured **JSON lines** (with a versioned `schema_version`,
`src_ip`/`src_port`, `event`, `reason`, `outcome`, …) on their own self-rotating stream — the
format a log collector (Vector / Fluent Bit / rsyslog / Splunk UF / Elastic Agent) tails and
forwards. The JSON stream is emitted independent of `RUST_LOG`, so a quiet operational filter
never suppresses security events. macOS ships no first-class network-syslog daemon (unified
logging replaced it), so a collector agent is the supported path off-box. Full schema +
copy-paste collector configs: **`docs/siem-forwarding.md`**.

(Log rotation is likewise env-tunable: `MACRDP_LOG_MAX_BYTES` (default 10 MiB) and
`MACRDP_LOG_MAX_FILES` (default 5); see `--log-dir`. The audit file has its own
`MACRDP_AUDIT_LOG_MAX_BYTES` / `MACRDP_AUDIT_LOG_MAX_FILES`.)

### Blank recovery + auto-reconnect (on by default with H.264)

The mstsc reconnect-blank auto-heal: on a detected blank the server sends a bare
core Deactivation–Reactivation that makes mstsc re-map its retained surface and
present again **in place** (~1-2 s, no disconnect); a connection drop — healed by
the client's auto-reconnect cookie — is only the fallback. Detection is
**link-aware**: the server measures each connection's TCP RTT and, on slow links
(≥ 80 ms) where the detection signal is unreliable, stands down instead of
dropping a working session. The defaults are right for almost everyone; tune via
`config.env` (keys shown) or the matching `MACRDP_*` env vars:

```
BLANK_RECOVERY=1              # master switch (0 = disable the detector entirely)   [env: MACRDP_BLANK_RECOVERY]
BLANK_RECOVERY_REACTIVATE=1   # 1 = reactivate-in-place (heals mstsc); 0 = drop-only  [MACRDP_BLANK_RECOVERY_REACTIVATE]
BLANK_RECOVERY_MAX_RTT_MS=80  # stand down at/above this link RTT (0 = always armed)  [MACRDP_BLANK_RECOVERY_MAX_RTT_MS]
AUTO_RECONNECT=1              # 0 = don't provision the auto-reconnect cookie         [MACRDP_AUTO_RECONNECT]
```

The expert window/timing tunables — same `config.env` keys, rarely needed (the
defaults are right for almost everyone):

```
BLANK_RECOVERY_ARM_MS=3000              # skip the connect-time churn before the detector evaluates     [MACRDP_BLANK_RECOVERY_ARM_MS]
BLANK_RECOVERY_MIN_QOE=24               # all-zero QoE reports (~3 s) to declare an ACTIVE blank         [MACRDP_BLANK_RECOVERY_MIN_QOE]
BLANK_RECOVERY_MAX_WAIT_MS=4000         # wall-clock fast-path: declare a STATIC blank after this many ms  [MACRDP_BLANK_RECOVERY_MAX_WAIT_MS]
BLANK_RECOVERY_MIN_WALL_REPORTS=1       # min all-zero reports the fast-path needs (skips QoE-less clients)  [MACRDP_BLANK_RECOVERY_MIN_WALL_REPORTS]
BLANK_RECOVERY_HEAL_CONFIRM_MS=8000     # after a reactivation, wait this long for a sustained heal before the fallback drop  [MACRDP_BLANK_RECOVERY_HEAL_CONFIRM_MS]
BLANK_RECOVERY_POST_ATTEMPT_ZEROS=3     # after a reactivation, drop on this many zero-render reports...  [MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS]
BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS=10000  # ...within this window (0 disables)              [MACRDP_BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS]
BLANK_RECOVERY_RETRY_MS=4000            # spacing between recovery attempts                              [MACRDP_BLANK_RECOVERY_RETRY_MS]
BLANK_RECOVERY_MAX_ATTEMPTS=1           # forced to >=2 when REACTIVATE=1 so the drop can be attempt 2   [MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS]
BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS=3  # storm guard: stop dropping after N blank-drops with no heal between  [MACRDP_BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS]
```

QoE-less clients (FreeRDP) and high-RTT links are never touched. A deeper
"established-session" tier — `BLANK_RECOVERY_{MIN_RENDER_REPORTS, ESTABLISHED_REPORTS,
ESTABLISHED_MIN_QOE, ESTABLISHED_MAX_WAIT_MS, ESTABLISHED_WALL_REPORTS}` — tolerates the
brief zero-EDR windows a healthy client produces mid-session; see the blank-recovery
notes in `docs/known-quirks.md` for the full story and the tuning history.

## Headless mode

`--virtual-display --width W --height H` attaches a display to the logged-in Mac desktop after authentication. Plain sessions release the display on every disconnect, so macOS can move its windows to the Mac. Hiding modes follow the lock policy below. This uses the undocumented `CGVirtualDisplay*` API.

By default the client chooses the size at connect and can resize the same display mid-session. The required dimensions (`VD_WIDTH` and `VD_HEIGHT` in `config.env`) are the fallback. To keep the display size fixed when a client rotates or resizes its window, add `--no-client-resolution` (`EXTRA_FLAGS="--no-client-resolution"`). For dynamic sizing with a ceiling, use `--max-client-size WxH` (`MAX_CLIENT_SIZE`).

As with an external monitor, macOS may move windows and desktop icons when the screen appears, changes size or disappears. macrdp keeps a snapshot of physical screen positions in memory. It tries to restore them on disconnect if the display ids and dimensions still match. In plain extended mode it also checks for changes after attaching or resizing the virtual display. Use `Ctrl+Alt+G` to gather windows on demand or `--restore-windows-on-disconnect` to gather them onto the remote screen at connect and back onto the Mac at disconnect. Neither restores individual window positions. Only Detach forces gathering. Remote main mode and both Blank modes respect the window setting. In Detach the controller shows the switch checked and disabled and remembers the previous preference. Detach forces gathering only on connect. Returning windows to an unlocked Mac requires an explicit opt-in.

macrdp reuses stable display identities and no longer saves session sizes. At startup in virtual mode it tries to remove `last-session-size` and `last-session-size.tmp` from `~/Library/Application Support/macrdp/`. It skips symlinks and files outside the old size format. macOS may retain ColorSync profiles and remembered display settings. macrdp never deletes system display records or older profiles. See [macOS gotchas](macos-gotchas.md).

To go *fully* headless while a client is connected, choose one of these options.

- **`--detach-primary`** — turns the backlight off on every built-in / external panel via `CGSConfigureDisplayEnabled`. Some displays keep showing the desktop even if the operation succeeds. In that case try one of the other modes.
- **`--capture-primary`** — takes exclusive `CGDisplayCapture` of every physical display and forces the gamma LUT to map every input to black. Backlight stays on but panels render solid black. Uses only public CG symbols.
- **`--shield-primary`** — covers the local screens with opaque black windows while allowing the Mac to lock.

All three modes require the bundled `macrdpshield` helper and permission to filter local input. Connecting does not trigger a lock. A reconnect or takeover during the protected interval reuses the desktop with its current lock state. Panels that wake late are checked again during a session. These modes share the logged-in console. A helper crash, secure input or a display change can defeat local protection.

Switching to Detach or either Blank mode in the controller initially enables locking. You can turn it off independently of automatic unlock.

- **`LOCK_ON_DISCONNECT=0` (server default)** keeps the display and guards for a 2.5 s reconnect grace. Local input and physical screens then return. By default the virtual display keeps its windows. With `RESTORE_WINDOWS_ON_DISCONNECT=1`, Detach and both Blank modes remove it after returning windows if Accessibility reports no remaining app windows on the virtual screens. The menu offers **Disconnect Virtual Display** while a display is retained. This can expose windows locally. The console is still usable and **not locked**.
- **`LOCK_ON_DISCONNECT=1`** keeps the guards for an additional `LOCK_ON_DISCONNECT_DELAY_MS` (default 22500, total about 25 s). An in-progress handshake can extend this by up to 30 s. Two consecutive locked readings allow display removal. After two failed attempts macrdp logs an error, retains the virtual display and restores the local console, which may still be unlocked. Set Require password to Immediately for the screen saver fallback.
- **`AUTO_UNLOCK=1`** allows automatic password entry on each authenticated connection, including reconnects and takeovers. Only one client can control the console. A new authenticated client replaces the old one. Automatic unlock runs only if the Mac is locked and protection and capture are ready. With both off the console keeps its current lock state during normal transitions. Neither option applies to plain virtual displays.

A protection failure or orderly service shutdown with a protected desktop requests a lock even when normal disconnect locking is off. Hardware and macOS determine how quickly detached screens return.

> **⚠ Security caveat for `--capture-primary`: the Mac cannot be locked while it's engaged.**
> Choosing Apple menu → Lock Screen (or ⌃⌘Q) appears to work but silently does nothing — the
> Mac stays fully unlocked, so anyone with physical access can move the mouse and land in your
> session. `CGDisplayCapture` takes exclusive ownership of the panels and `loginwindow` cannot
> draw its lock screen onto a captured display. The blank screen is a gamma clamp, **not** a
> security boundary — it restores to a live, unlocked desktop if macrdp exits or is killed.
> Experimentally isolated (capture off → locks normally; killing our `caffeinate` changes
> nothing), so it is specific to capture mode — **a plain `--virtual-display` session locks
> fine**. To secure the Mac, disconnect (capture releases on last-client disconnect) or don't
> use capture mode. Remote unlock is impossible regardless: macOS blocks synthetic input to the
> login window. See [known-quirks.md](known-quirks.md).

## Examples

```bash
# Default — loopback only, mirror primary panel, prompt for password.
./macrdp

# Accept LAN connections, force a non-$USER account.
# NETWORK EXPOSURE: --bind 0.0.0.0 opens the port to your LAN. Keep it on a
# network you control. Do NOT port-forward / expose it to the public internet —
# even with TLS + NLA/CredSSP + rate-limit/lockout, the production answer for any
# RDP server is to reach it over a VPN or an RD Gateway, never a raw public IP.
./macrdp --bind 0.0.0.0:3390 --username clint

# Higher frame rate, custom cert dir.
./macrdp --fps 30 --cert-dir ~/.macrdp-certs

# Legacy bitmaps only, not H.264 (the default). H.264 has much lower bandwidth
# and looks crisper on mstsc / Microsoft Remote Desktop / FreeRDP / Thincast;
# use this only for a client that has trouble with it.
./macrdp --no-h264

# Make Windows shortcuts (Ctrl+C/V/X/…) drive macOS copy/paste; keep VSCode's
# integrated terminal on real Ctrl.
./macrdp --map-ctrl-to-cmd --no-remap-apps com.microsoft.VSCode

# Verbose logs (DEBUG level).
./macrdp -v

# Use the client's resolution with a 1440p fallback.
./macrdp --virtual-display --width 2560 --height 1440

# Keep the virtual display at 1440p across client rotations and resizes.
./macrdp --virtual-display --width 2560 --height 1440 --no-client-resolution

# Follow the client size and give the virtual display the menu bar.
./macrdp --virtual-display --width 2560 --height 1440 --make-primary

# Fully headless on connect: physical panels go dark, revived on disconnect.
./macrdp --virtual-display --width 2560 --height 1440 --detach-primary

# Same idea, for hardware where --detach-primary doesn't actually blank the panel.
./macrdp --virtual-display --width 2560 --height 1440 --capture-primary

# Non-interactive launch (used by dist/install.sh): password from Keychain.
./macrdp --keychain

# Quick dev test on loopback — skips PAM, accepts --password verbatim.
./macrdp --skip-auth --password test

# Use the eager Windows→Mac file paste path (default is lazy / on-demand).
./macrdp --no-lazy-paste
```
