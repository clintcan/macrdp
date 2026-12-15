# Video: H.264/EGFX, display resolution, and aspect handling

How macrdp chooses between H.264, RemoteFX Progressive and legacy bitmaps, plus Retina
capture (`--hidpi`), client-resolution auto-adopt and letterboxing, the mstsc
reconnect quirk and its fixes, and the color-conversion implementation notes.

## Display resolution (`--hidpi`)

By default macrdp captures and advertises the Mac's **logical** resolution — the points it reports in System Settings (e.g. 1512×982 on a default-scaled 14" MacBook). On a Retina panel that's half the physical pixels, so any client whose window is larger upscales it and text looks soft.

Pass **`--hidpi`** to capture at the display's **backing (Retina) pixel resolution** instead (e.g. 3024×1964) — clients then render crisp native pixels. It's **opt-in** because it's ~4× the pixels:

- **Pair it with H.264 (the default).** H.264 compresses the higher resolution cleanly and the client downscales it sharply — that's the real "Retina remote desktop" experience. On Progressive or legacy bitmaps, a full repaint can cost considerably more at Retina resolution.
- **mstsc feels laggy at HiDPI.** mstsc decodes 4× the pixels every frame and its ~2-frame presentation buffer now holds 4×-bigger frames, so responsiveness drops. **Thincast / FreeRDP stay snappy** — their H.264 decoders keep up. The server itself isn't the bottleneck (it encodes a 3024×1964 frame in ~10 ms, well inside the 60fps budget); the cost is client-side decode. Prefer a capable client if you want HiDPI.
- Ignored when you pass explicit `--width`/`--height` (you've chosen the size) or with `--virtual-display` (already an explicit resolution).

Input and cursor are resolution-correct at any setting — clicks land precisely and the pointer stays normal-sized.

### Aspect ratio (auto-size path)

By default macrdp serves exactly the resolution the connecting client requests (e.g. mstsc full-screen on a 1920×1080 monitor gets a 1920×1080 session). When that resolution's aspect ratio differs from the Mac's panel (e.g. a 16:9 client against a 16:10 MacBook), macrdp **preserves the Mac's aspect ratio and adds black bars** (letterbox top/bottom or pillarbox left/right) so the picture isn't distorted, and maps mouse input into the centered picture so clicks stay accurate. Verified: a 1512×982 Mac served to a 1920×1080 client produces a centered 1663×1080 image with 128 px bars each side.

Pass **`--stretch`** to instead fill the whole frame (the old behavior) — no bars, but the image is non-uniformly scaled on an aspect mismatch (e.g. ~13.5% vertical compression for 16:10→16:9). `--stretch` has no effect when the aspect already matches, or with explicit `--width`/`--height` (those always stretch). With scaling, single-screen bitmap updates compare the output pixels because ScreenCaptureKit reports changes in source coordinates. On **mstsc with H.264**, scaling can amplify the delay before the last frame appears.

## Choosing a video codec

Leave **H.264 video** on (the default). This enables the EGFX graphics channel. macrdp chooses a codec from the capabilities the client sends at connection time. Windows App versions on different platforms can negotiate different codecs. Check **Advanced → Open Logs** in the controller or the server log (normally `~/Library/Logs/macrdp.log` under launchd) after connecting.

| Log entry | What the session uses |
|---|---|
| `EGFX channel ready (H.264 active)` | Hardware-encoded AVC420. Supported by mstsc, FreeRDP with an H.264 decoder and Windows App for macOS. |
| `EGFX channel ready (RemoteFX Progressive active)` | RemoteFX Progressive over TCP. The negotiated EGFX set is 10.4–10.7 with `AVC_DISABLED`. |
| `serving legacy BitmapUpdate`, `sending legacy bitmap updates` or `video codec: legacy bitmap path` | Legacy bitmaps. A late EGFX negotiation can still take over, so check for a later channel-ready line. |

**Progressive** needs the default single-screen BGRA capture with EGFX on TCP. Enabling `--multi-monitor`, `--capture-nv12` or `--udp-migrate-egfx` rules it out. Even if no tunnel opens, selecting UDP video excludes Progressive. Only the first pass is sent, so fine text may look softer than with bitmaps. An initial picture or a forced repaint covers the whole surface. Incremental updates encode only changed 64×64 tiles. While the encoder is busy or waiting for client acknowledgements, macrdp keeps only the newest pending capture. Each comparison uses the last frame queued for transmission, so changes in skipped samples still reach the client.

**Flow control.** While minimized, capture and the Progressive worker pause together. Restoring the window requests a full repaint on the existing surface. At the negotiated credit limit or 64 outstanding frames, the worker waits for acknowledgement without periodically resetting the surface. If the client stops acknowledging indefinitely without explicitly suspending acknowledgements, video can stay paused until a reconnect.

**Bandwidth.** Progressive uses `--bitrate` (`BITRATE`, default 6 Mbps) to space out frames according to the last encoded size. The pacing delay is capped at 200 ms. Waiting for the client to catch up can take longer. Large redraws can exceed the target. Adaptive bitrate and lossless text refinement apply only to H.264. For a slow link, try a lower client resolution first, especially for scrolling and video.

**Legacy bitmaps** cover clients without usable EGFX. Available options include RemoteFX, QOI, NSCodec and RDP bitmap compression. `BITRATE` does not limit legacy traffic.

**Compatibility.** Progressive is off by default. Enable it in **Media**, set `ENABLE_PROGRESSIVE=1` in `config.env` or export `MACRDP_ENABLE_PROGRESSIVE=1` for the CLI. To force legacy bitmaps for every client, use `--no-h264` (`ENABLE_H264=0`). Apply configuration changes when it is safe to restart the server and reconnect.

### Testing Progressive decoding

The macOS test `conn_test::progressive_client_decodes_a_desktop_and_one_changed_tile` exercises capability negotiation, the IronRDP decoder, frame acknowledgements, a partial update, a repaint and a resize. For an independent decoder check, install `freerdp3-dev` and `pkg-config` on Ubuntu 24.04 and run `scripts/test-progressive-freerdp.sh` from the repository root. The script generates test images, decodes them with FreeRDP and checks the resulting pixels. To verify a specific device, check the negotiation log, scroll, stop on a static page and rotate the display. Confirm the last update arrives without another input event.

## Video (H.264)

The default AVC420 path uses VideoToolbox over the EGFX virtual channel (MS-RDPEGFX).

- **Wire format.** The AVC420 payload is Annex-B framed (what Microsoft's decoder expects). The bitstream is verified rendering on `mstsc` and on FreeRDP built with H.264 (e.g. the [Thincast client]).
- **Bitrate.** `--bitrate N` sets the H.264 target in megabits/sec (default `6`). With `--adaptive-bitrate` it sets the ceiling. Raising it sharpens detail but grows each frame, so the big per-frame writes are more likely to fill the socket buffer and delay audio on a constrained link — `6` is a good balance; try `8`–`12` if you have headroom.
- **Color.** The stream is encoded as full-range BT.709. This matters for `mstsc`, which reads AVC420 luma as full-range regardless of the bitstream flag — video-range output otherwise renders washed-out / lighter there. FreeRDP honors the flag and is correct either way. To get full range we convert each captured BGRA frame to full-range NV12 ourselves (VideoToolbox would otherwise emit video-range from a BGRA source); that conversion is **vImage**-accelerated — see [Color conversion: scalar vs vImage](#color-conversion-scalar-vs-vimage).
- **Frame rate.** The capture rate defaults to **60fps** with EGFX enabled and 15 with `--no-h264`. mstsc holds a fixed ~2-frame presentation buffer for the H.264 stream, so at 30fps typing lags ~2 keystrokes (~66ms) while at 60fps that buffer is ~33ms and feels immediate. FreeRDP-based clients don't buffer this way and are snappy at any rate. Set `--fps` explicitly to override (lower it to save CPU/bandwidth if your client/link doesn't need 60).
- **Keyframes.** A keyframe (IDR) is forced on the first frame, then periodically every `--keyframe-interval` seconds (default `2`) as a safety net — some clients (mstsc) only fully recover a transient decode glitch on the next IDR, so a long interval leaves garbled regions (notably text) lingering. Lower it for faster recovery at the cost of bandwidth/quality; raise it for smoother typing. Optionally, pass **`--keyframe-on-change`** (off by default) to additionally force an IDR whenever a large area changes at once (window-to-front, scroll, app launch) and briefly after a mouse click, so big updates land immediately instead of waiting for the periodic interval (rising-edge detection keeps sustained churn like video from forcing an IDR every frame). It's off by default because the periodic interval plus the trailing flush-burst (`--flush-frames`) already drain mstsc's presentation buffer, so the extra forced IDRs mostly just spend bitrate/quality at a fixed bitrate for no typing benefit — enable it only if large updates visibly lag on your client/link. When enabled, the trigger thresholds are tunable: `--keyframe-change-pct` (default 20, the dirty-area % that fires an IDR), `--keyframe-click-pct` (default 5, the lowered threshold after a click), and `--keyframe-click-window-ms` (default 400, how long that lowered threshold lasts).
- **Flush frames (`--flush-frames`, default `4`).** ScreenCaptureKit only delivers a frame when the screen changes, so after the last keystroke before a pause there are no further frames to push it through mstsc's ~2-frame AVC420 presentation buffer — it would strand there until the next change or periodic keyframe (the classic "typing follows the keyframe" lag). After each change the server re-submits the last frame this many times as cheap skip-P-frames, draining the buffer so the change appears within a couple of frame intervals (~33 ms at 60fps), then goes quiet. mstsc needs ≥2; raise if a slight trailing lag remains, or set `0` to disable.
- **Lossless text (default on; `--no-lossless-text` / `LOSSLESS_TEXT=0` turns it off).** AVC420 keeps a quarter of the chroma, so colored text is blurred. Each H.264 frame therefore updates only the 32-pixel tiles that changed (AVC420 region rectangles, found by comparing each captured frame with the one before), plus the tiles the client still shows from H.264. 200 ms after the last H.264 frame, when every H.264 frame has gone out and been acknowledged, those tiles that look like text or UI (few distinct colors; more allowed when the picture is scaled) are sent again with ClearCodec (MS-RDPEGFX 2.2.4.1, lossless), in ZGFX-compressed frames of about 64 KB, one per client acknowledgement. Later H.264 frames leave those tiles alone until they change again, so text stays exact; a periodic keyframe also updates only the changed tiles. A forced keyframe (first frame, new surface, resume after minimize, blank recovery, the resync hotkey) repaints the whole surface, and its tiles are refined again. A frame that changes no tile on the client is not encoded. A ClearCodec frame goes only when every H.264 frame sent was acknowledged, so it does not add to a queue on a slow link. The cost is a burst of data after each change (when all text rows of a 1280x720 test page, 1280x228 pixels, changed: about 220 KB more on the wire than without it) and the frame compare. Not done with `--capture-nv12` (the picture is 4:2:0 already), with several monitors, or while EGFX is on the lossy UDP tunnel; those keep whole-frame updates.

### Checking the final bitmap update

Use a release build with `--no-h264` and confirm `video codec: legacy bitmap path`
in the server log. Connect with mstsc or FreeRDP and repeat each run on a
bandwidth-limited link:

| Capture | Additional server flags |
|---|---|
| Native mirror | `--no-client-resolution` |
| Scaled mirror | `--width 1200 --height 590` (pick a size different from the Mac's logical and backing sizes) |
| Virtual display, split first paint | `--virtual-display --no-client-resolution --width 1920 --height 1080` |

Check the entire first paint, including the bottom strip. Quickly scroll a page of
numbered lines, stop, type one final character and let the desktop go idle. Check
that both the character and the last visible lines match the source without moving
the pointer or forcing a refresh. Repeat the scaled case in Windows App on iOS
at 1200 × 590 and 1×. Record the client, actual session size and any regions that
only catch up after another repaint.

### Known limitations

- **Reconnecting `mstsc` to a still-running macrdp can show a black screen** (with a live cursor). This is an mstsc-specific quirk: it retains EGFX surfaces for the lifetime of its process and mis-composites on reconnect. It is *not* a server bug — FreeRDP reconnects cleanly over the same stream. **The server now self-heals it in place** (default, with H.264): on a detected blank it sends a bare core RDP Deactivation–Reactivation that preserves the EGFX channel/surface, and mstsc re-maps its retained surface and presents again in ~1–2 s with no disconnect (see the blank-recovery notes in [known-quirks.md](known-quirks.md)). If the automatic recovery ever fails to heal, **close + reopen the mstsc window** — quitting the client clears its surface cache, so the desktop renders every time (no Windows reboot needed). (A server-side fresh-surface-id workaround, and an earlier fork-a-fresh-worker-process-per-connection model, were both tried before the in-place reactivation superseded them.)
- H.264 is **macOS-only** (VideoToolbox) and still maturing — bitrate and keyframe behavior are tunable (above), but dirty-region *encoding* is not yet done: every frame is a full encode (dirty rects are used only to time on-demand keyframes, not to encode sub-regions; with lossless text the AVC420 regions limit what the client copies, not what is encoded). H.264's own inter-prediction keeps unchanged regions cheap regardless.

### Color conversion: scalar vs vImage

*(Implementation detail — skip unless you're profiling CPU or porting the encoder.)*

VideoToolbox, given a BGRA source, emits **video-range** YUV (luma 16–235). `mstsc` reads AVC420 luma as **full-range**, so that looks washed out (see **Color** above). The fix is to hand VideoToolbox a YUV buffer that's already full-range, which means doing the BGRA → full-range BT.709 NV12 (`420f`) color conversion ourselves, once per captured frame, on the capture thread.

That conversion is a real per-frame cost, so it's done with **vImage** (Apple's Accelerate framework), which runs the RGB→Y'CbCr math on the CPU's vector units (NEON on Apple Silicon). A scalar reference implementation (a plain Rust loop) is kept as well: it's the fallback for any frame vImage declines (e.g. odd dimensions), the oracle the vImage path is unit-tested against, and the baseline below. Both produce identical output (within ±1 rounding).

Single-thread cost per frame, Apple M3 (`cargo test --release bench_nv12_full_range -- --ignored --nocapture`):

| Resolution | scalar | vImage | speedup |
|---|---:|---:|---:|
| 1470×956 | 3.36 ms | 0.12 ms | ~29× |
| 1920×1080 | 4.98 ms | 0.16 ms | ~32× |
| 2560×1440 | 8.88 ms | 0.33 ms | ~27× |
| 3840×2160 (4K) | 20.0 ms | 0.84 ms | ~24× |

At 60fps the frame budget is 16.67 ms. The scalar path is fine at 1080p (~30% of one core) but **exceeds the budget at 4K**, where it would cap the achievable frame rate before the encoder even runs; vImage keeps the conversion at ~1% of budget across the board, so it's never the bottleneck. The implementation lives in `src/videotoolbox.rs` (`bgra_to_nv12_full_range_vimage`, with `bgra_to_nv12_full_range` as the scalar reference).

[Thincast client]: https://thincast.com/en/products/client
