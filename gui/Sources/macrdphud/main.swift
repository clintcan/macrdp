// macrdp app-switcher HUD helper.
//
// A tiny AppKit process that draws a non-activating overlay panel showing the
// macrdp app switcher (Cmd+Tab / Option+Tab). macrdp captures the whole display
// via ScreenCaptureKit with NO window exclusions, so this real on-screen panel is
// captured for free and the remote RDP client sees it — at zero per-frame cost to
// macrdp's capture loop (unlike the old in-frame composited overlay).
//
// It must be a separate process because AppKit UI needs the main thread + a pumped
// runloop, and macrdp's main thread is owned by tokio with no AppKit runloop.
//
// IPC: stdin is one end of a Unix socket pair macrdp created when it spawned us;
// nothing listens on a port, so no other process can reach this helper. macrdp
// pushes framed commands (opcode u8, big-endian lengths):
//   SHOW(1):    [display_id:u32][seq:u32][cursor:u16][count:u16] then count×([pid:i32][name_len:u16][name_utf8])
//   ADVANCE(2): [cursor:u16]
//   HIDE(3):    (no payload)
// Best-effort: macrdp fire-and-forgets; if we're down the switch still works.
//
// After each SHOW we write one LAYOUT(0x81) back on the same socket, so macrdp
// can hit-test the pointer against the icons (hover selects, click switches):
//   LAYOUT(0x81): [seq:u32][panel x,y,w,h: f32×4][count:u16] then count×([pid:i32][x,y,w,h: f32×4])
// `seq` echoes the SHOW's, so macrdp only uses the answer to the SHOW on screen.
// Rects are global CoreGraphics points (top-left origin), the space macrdp posts
// mouse events in. The panel itself keeps ignoring mouse events: macrdp swallows
// clicks on it, so it never takes focus.
//
// SPIKE NOTE: this first cut renders a name row (no app icons yet) to validate the
// real-window-capture approach end-to-end. Icons land once the spike gate passes.

import AppKit
import Darwin
import UniformTypeIdentifiers

// Parent (macrdp) pid to watch; if set and the parent dies, we exit so no stray
// helper lingers. macrdp passes MACRDP_HUD_PARENT.
let PARENT_PID: pid_t? = ProcessInfo.processInfo.environment["MACRDP_HUD_PARENT"].flatMap { Int32($0) }

struct AppEntry {
    let pid: pid_t
    let name: String
}

enum HudCommand {
    case show(displayID: CGDirectDisplayID, seq: UInt32, cursor: Int, apps: [AppEntry])
    case advance(cursor: Int)
    case hide
}

// MARK: - Overlay view (icon row, native Cmd+Tab look)

struct HudItem {
    let name: String
    let icon: NSImage
}

final class HudView: NSView {
    var items: [HudItem] = []
    var cursor: Int = 0

    // Icon edge is chosen per-SHOW so the row always fits the display (native
    // Cmd+Tab shrinks the icons when many apps are open); see `iconEdge(for:in:)`.
    var iconEdge: CGFloat = defaultIcon

    static let defaultIcon: CGFloat = 144 // few-apps size (native uses a large icon)
    static let minIcon: CGFloat = 32     // floor when many apps are open
    static let cellPad: CGFloat = 12     // padding around each icon (also the highlight inset)
    static let gap: CGFloat = 8
    static let outer: CGFloat = 20       // panel margin
    static let nameH: CGFloat = 28       // selected-name label strip below the row
    static let corner: CGFloat = 28      // panel corner radius (matches the blur mask)

    var cell: CGFloat { iconEdge + Self.cellPad * 2 }

    /// Cell `i`'s rect in view coordinates (bottom-left origin), as `draw` lays it out.
    func cellRect(_ i: Int) -> NSRect {
        let cx = Self.outer + CGFloat(i) * (cell + Self.gap)
        return NSRect(x: cx, y: Self.outer + Self.nameH, width: cell, height: cell)
    }

    func size(for count: Int) -> NSSize {
        let n = max(count, 1)
        let w = Self.outer * 2 + CGFloat(n) * cell + CGFloat(n - 1) * Self.gap
        return NSSize(width: w, height: Self.outer * 2 + cell + Self.nameH)
    }

    // Largest icon edge (<= defaultIcon) that keeps `count` cells within `avail`
    // px of width, floored at minIcon. Invert the width formula for the icon:
    //   avail = outer*2 + count*(icon + cellPad*2) + (count-1)*gap
    static func iconEdge(for count: Int, in avail: CGFloat) -> CGFloat {
        let n = CGFloat(max(count, 1))
        let fixed = outer * 2 + (n - 1) * gap + n * cellPad * 2
        let fit = (avail - fixed) / n
        return max(minIcon, min(defaultIcon, fit))
    }

    override var isFlipped: Bool { false } // bottom-left origin

    override func draw(_ dirtyRect: NSRect) {
        let n = items.count
        guard n > 0 else { return }
        for (i, item) in items.enumerated() {
            let cellRect = self.cellRect(i) // icons sit above the name strip
            if i == cursor {
                // Dark rounded tile BEHIND the icon: it fills the icon's own
                // transparent margin (so there's no light gap around the icon) and
                // extends `border` px past the icon as the ring. Drawn before the
                // icon so the icon sits on top of it. border=0 => the visible dark
                // is just the icon's built-in padding (thinnest with no gap).
                let border: CGFloat = 0
                let tileRect = cellRect.insetBy(dx: Self.cellPad - border, dy: Self.cellPad - border)
                let radius = cell * 0.2
                let fill = NSBezierPath(roundedRect: tileRect, xRadius: radius, yRadius: radius)
                NSColor(white: 0.22, alpha: 0.6).setFill() // dark, translucent
                fill.fill()
            }
            let iconRect = cellRect.insetBy(dx: Self.cellPad, dy: Self.cellPad)
            item.icon.draw(in: iconRect, from: .zero, operation: .sourceOver, fraction: 1.0)
        }
        // Selected app's name, in dark text centered UNDER the selected icon
        // (native light-switcher behavior), clamped within the panel.
        if cursor >= 0, cursor < n {
            let style = NSMutableParagraphStyle()
            style.alignment = .center
            style.lineBreakMode = .byTruncatingTail
            let attrs: [NSAttributedString.Key: Any] = [
                .foregroundColor: NSColor(white: 0.0, alpha: 0.85),
                .font: NSFont.systemFont(ofSize: 15, weight: .medium),
                .paragraphStyle: style,
            ]
            // Vertically center the single line in the bottom name strip.
            let lineH = (attrs[.font] as! NSFont).ascender - (attrs[.font] as! NSFont).descender
            let stripY = Self.outer + (Self.nameH - lineH) / 2
            let selCenterX = Self.outer + CGFloat(cursor) * (cell + Self.gap) + cell / 2
            // Size the label to the actual text and center it EXACTLY under the
            // selected icon; only clamp when the text would overflow the panel
            // (so a long name near an edge still centers on the icon otherwise).
            let name = items[cursor].name as NSString
            let maxW = bounds.width - Self.outer * 2
            let textW = min(name.size(withAttributes: attrs).width.rounded(.up), maxW)
            var tx = selCenterX - textW / 2
            tx = max(Self.outer, min(tx, bounds.width - Self.outer - textW))
            let strip = NSRect(x: tx, y: stripY, width: textW, height: lineH)
            name.draw(in: strip, withAttributes: attrs)
        }
    }
}

// MARK: - Non-activating panel

final class HudPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

// MARK: - Controller

final class HudController {
    /// Called on the main thread with each SHOW's layout, for the IPC server to
    /// send back to macrdp.
    var onLayout: ((Data) -> Void)?
    private var panel: HudPanel?
    private let view = HudView()
    // Cache resolved icons per pid. NSRunningApplication.icon is flaky on repeated
    // calls (returns nil intermittently → blank cells across sessions); resolving
    // from the bundle on disk is deterministic, and caching makes it stick.
    private var iconCache: [pid_t: NSImage] = [:]
    private lazy var genericIcon: NSImage = NSWorkspace.shared.icon(for: .applicationBundle)

    private func icon(forPid pid: pid_t) -> NSImage {
        if let cached = iconCache[pid] { return cached }
        var img: NSImage?
        if let app = NSRunningApplication(processIdentifier: pid) {
            if let url = app.bundleURL {
                img = NSWorkspace.shared.icon(forFile: url.path) // reliable, non-nil for a real path
            }
            if img == nil { img = app.icon } // fallback for bundle-less procs
        }
        let resolved = img ?? genericIcon
        iconCache[pid] = resolved
        return resolved
    }

    func apply(_ cmd: HudCommand) {
        switch cmd {
        case let .show(displayID, seq, cursor, apps):
            show(displayID: displayID, seq: seq, cursor: cursor, apps: apps)
        case let .advance(cursor):
            view.cursor = cursor
            view.needsDisplay = true
        case .hide:
            panel?.orderOut(nil)
        }
    }

    private func ensurePanel() -> HudPanel {
        if let p = panel { return p }
        let p = HudPanel(
            contentRect: NSRect(x: 0, y: 0, width: 200, height: 80),
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false)
        p.level = .popUpMenu
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = false
        p.isFloatingPanel = true
        p.hidesOnDeactivate = false
        p.ignoresMouseEvents = true
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .stationary]

        // Rounded translucent light slab, styled to read as the native Cmd+Tab
        // switcher: continuous (squircle) corner + a faint hairline border.
        let blur = NSVisualEffectView()
        blur.material = .popover // light translucent panel (matches the native switcher)
        blur.appearance = NSAppearance(named: .vibrantLight) // keep it light regardless of desktop
        blur.state = .active
        blur.blendingMode = .behindWindow
        blur.alphaValue = 0.72 // more see-through than .popover's default (icons/text stay solid)
        blur.wantsLayer = true
        blur.layer?.cornerRadius = HudView.corner
        blur.layer?.cornerCurve = .continuous
        blur.layer?.masksToBounds = true
        blur.layer?.borderWidth = 1
        blur.layer?.borderColor = NSColor(white: 0.0, alpha: 0.10).cgColor
        blur.translatesAutoresizingMaskIntoConstraints = false
        view.translatesAutoresizingMaskIntoConstraints = false

        let container = NSView()
        container.addSubview(blur)
        container.addSubview(view)
        NSLayoutConstraint.activate([
            blur.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            blur.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            blur.topAnchor.constraint(equalTo: container.topAnchor),
            blur.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            view.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            view.topAnchor.constraint(equalTo: container.topAnchor),
            view.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])
        p.contentView = container
        panel = p
        return p
    }

    private func screen(for displayID: CGDirectDisplayID) -> NSScreen? {
        let key = NSDeviceDescriptionKey("NSScreenNumber")
        return NSScreen.screens.first {
            ($0.deviceDescription[key] as? NSNumber)?.uint32Value == displayID
        }
    }

    private func show(displayID: CGDirectDisplayID, seq: UInt32, cursor: Int, apps: [AppEntry]) {
        let p = ensurePanel()
        // Resolve each app's icon (main thread) via the cache → bundle on disk.
        let items = apps.map { HudItem(name: $0.name, icon: icon(forPid: $0.pid)) }
        view.items = items
        view.cursor = min(max(cursor, 0), max(items.count - 1, 0))

        // NSScreen.frame is already global Cocoa (bottom-left) coords — no
        // CG→Cocoa conversion needed. Fall back to the main screen.
        let scr = screen(for: displayID) ?? NSScreen.main ?? NSScreen.screens.first
        let f = scr?.frame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        // Shrink the icons so the switcher stays within ~80% of the display width
        // when many apps are open (native behavior); large icons for a few apps.
        view.iconEdge = HudView.iconEdge(for: items.count, in: f.width * 0.8)
        view.needsDisplay = true

        let size = view.size(for: items.count)
        let origin = NSPoint(x: f.midX - size.width / 2, y: f.midY - size.height / 2)
        p.setFrame(NSRect(origin: origin, size: size), display: true)
        // orderFrontRegardless, never makeKey — must not steal focus from the
        // app macrdp just AX-activated.
        p.orderFrontRegardless()
        onLayout?(layoutMessage(seq: seq, panel: p, apps: apps))
    }

    /// LAYOUT(0x81) for the panel as placed: every rect converted from Cocoa
    /// global coordinates (bottom-left origin, primary screen at 0,0) to
    /// CoreGraphics global coordinates (top-left origin).
    private func layoutMessage(seq: UInt32, panel p: HudPanel, apps: [AppEntry]) -> Data {
        let primaryH = NSScreen.screens.first?.frame.height ?? 0
        func cg(_ r: NSRect) -> NSRect {
            NSRect(x: r.minX, y: primaryH - r.maxY, width: r.width, height: r.height)
        }
        var d = Data([0x81])
        withUnsafeBytes(of: seq.bigEndian) { d.append(contentsOf: $0) }
        func f32(_ v: CGFloat) { withUnsafeBytes(of: Float32(v).bitPattern.bigEndian) { d.append(contentsOf: $0) } }
        func rect(_ r: NSRect) { f32(r.minX); f32(r.minY); f32(r.width); f32(r.height) }
        let frame = p.frame
        rect(cg(frame))
        let count = UInt16(min(apps.count, Int(UInt16.max)))
        withUnsafeBytes(of: count.bigEndian) { d.append(contentsOf: $0) }
        for (i, a) in apps.prefix(Int(count)).enumerated() {
            withUnsafeBytes(of: a.pid.bigEndian) { d.append(contentsOf: $0) }
            let local = view.cellRect(i)
            rect(cg(local.offsetBy(dx: frame.minX, dy: frame.minY)))
        }
        return d
    }
}

// MARK: - IPC server (macrdp's socket on stdin, on a background thread)

final class IpcServer {
    private let onCommand: (HudCommand) -> Void

    init(onCommand: @escaping (HudCommand) -> Void) {
        self.onCommand = onCommand
    }

    func start() {
        Thread.detachNewThread { [weak self] in self?.run() }
    }

    /// Serve macrdp's commands from stdin until it closes (macrdp exited, or
    /// dropped the stream after a failed write), then exit: no one else can
    /// ever reach this helper.
    private func run() {
        serve(STDIN_FILENO)
        FileHandle.standardError.write("hud: macrdp closed the channel — exiting\n".data(using: .utf8)!)
        exit(0)
    }

    private func readFull(_ fd: Int32, _ count: Int) -> Data? {
        var buf = Data(count: count)
        var got = 0
        let ok = buf.withUnsafeMutableBytes { (raw: UnsafeMutableRawBufferPointer) -> Bool in
            let base = raw.baseAddress!
            while got < count {
                let n = recv(fd, base + got, count - got, 0)
                if n <= 0 { return false }
                got += n
            }
            return true
        }
        return ok ? buf : nil
    }

    private func be16(_ d: Data, _ off: Int) -> Int { Int(d[off]) << 8 | Int(d[off + 1]) }
    private func be32(_ d: Data, _ off: Int) -> UInt32 {
        (UInt32(d[off]) << 24) | (UInt32(d[off + 1]) << 16) | (UInt32(d[off + 2]) << 8) | UInt32(d[off + 3])
    }
    private func i32(_ d: Data, _ off: Int) -> Int32 { Int32(bitPattern: be32(d, off)) }

    private func serve(_ fd: Int32) {
        while true {
            guard let op = readFull(fd, 1) else { return }
            switch op[op.startIndex] {
            case 1: // SHOW
                guard let head = readFull(fd, 12) else { return }
                let displayID = be32(head, 0)
                let seq = be32(head, 4)
                let cursor = be16(head, 8)
                let count = be16(head, 10)
                var apps: [AppEntry] = []
                apps.reserveCapacity(count)
                for _ in 0..<count {
                    guard let ph = readFull(fd, 6) else { return }
                    let pid = i32(ph, 0)
                    let nlen = be16(ph, 4)
                    let name: String
                    if nlen > 0 {
                        guard let nb = readFull(fd, nlen) else { return }
                        name = String(data: nb, encoding: .utf8) ?? "?"
                    } else {
                        name = "?"
                    }
                    apps.append(AppEntry(pid: pid, name: name))
                }
                emit(.show(displayID: displayID, seq: seq, cursor: cursor, apps: apps))
            case 2: // ADVANCE
                guard let b = readFull(fd, 2) else { return }
                emit(.advance(cursor: be16(b, 0)))
            case 3: // HIDE
                emit(.hide)
            default:
                return // unknown opcode: the stream can't be resynced, so stop (and exit)
            }
        }
    }

    /// Send `data` to macrdp on the same socket, all or nothing. Called on the
    /// main thread, so it mustn't block on a macrdp that isn't reading: if the
    /// socket has no room the whole reply is dropped (macrdp only loses hover
    /// and click for that SHOW; the `seq` keeps the next one usable). Once part
    /// of a reply has gone out the rest must follow or the stream is corrupt,
    /// so the remainder is sent blocking, bounded by a send timeout; if even
    /// that fails, exit (macrdp sees end-of-file, as if the helper died).
    func reply(_ data: Data) {
        data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            let base = raw.baseAddress!
            var off = send(STDIN_FILENO, base, raw.count, MSG_DONTWAIT)
            if off <= 0 { return } // no room (or gone): nothing sent, nothing to undo
            var tv = timeval(tv_sec: 0, tv_usec: 200_000)
            setsockopt(STDIN_FILENO, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
            while off < raw.count {
                let n = send(STDIN_FILENO, base + off, raw.count - off, 0)
                if n <= 0 {
                    FileHandle.standardError.write("hud: couldn't finish a layout reply — exiting\n".data(using: .utf8)!)
                    exit(0)
                }
                off += n
            }
        }
    }

    private func emit(_ cmd: HudCommand) {
        DispatchQueue.main.async { self.onCommand(cmd) }
    }
}

// MARK: - Parent-death watch

func watchParent(_ pid: pid_t) {
    Thread.detachNewThread {
        while true {
            if kill(pid, 0) != 0 { exit(0) } // parent gone
            Thread.sleep(forTimeInterval: 2.0)
        }
    }
}

// MARK: - Entry

let app = NSApplication.shared
app.setActivationPolicy(.accessory) // no Dock icon; safe runloop. (.prohibited is a post-spike option)
let controller = HudController()
let server = IpcServer { controller.apply($0) }
controller.onLayout = { server.reply($0) }
server.start()
if let pp = PARENT_PID { watchParent(pp) }
app.run()
