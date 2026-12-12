import AppKit
import SwiftUI

/// A file drag from the controller into a Privacy & Security app list.
struct ServerAppDrag: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> IconView {
        let view = IconView(frame: .zero)
        view.imageScaling = .scaleProportionallyUpOrDown
        view.isEditable = false
        view.setAccessibilityLabel("macrdp server app")
        view.setAccessibilityHelp("Drag this icon to the permission list or use the Add button to select macrdp.app.")
        view.toolTip = "Drag macrdp.app to the permission list"
        return view
    }

    func updateNSView(_ view: IconView, context: Context) {
        guard view.url != url else { return }
        view.url = url
        view.image = NSWorkspace.shared.icon(forFile: url.path)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: IconView, context: Context) -> CGSize? {
        nsView.intrinsicContentSize
    }

    static func pasteboardItem(for url: URL) -> NSPasteboardItem? {
        guard url.isFileURL, url.pathExtension.lowercased() == "app" else { return nil }
        let item = NSPasteboardItem()
        guard item.setString(url.absoluteString, forType: .fileURL) else { return nil }
        return item
    }

    static func operations(for context: NSDraggingContext) -> NSDragOperation {
        context == .outsideApplication ? [.copy, .link, .generic] : []
    }

    final class IconView: NSImageView, NSDraggingSource {
        var url: URL?
        private var grab: NSPoint?

        override var intrinsicContentSize: NSSize { NSSize(width: 60, height: 60) }
        override var mouseDownCanMoveWindow: Bool { false }

        override func resetCursorRects() {
            super.resetCursorRects()
            addCursorRect(bounds, cursor: .openHand)
        }

        // Keep System Settings in front while dragging from an inactive guide.
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func shouldDelayWindowOrdering(for event: NSEvent) -> Bool { true }

        override func mouseDown(with event: NSEvent) {
            grab = convert(event.locationInWindow, from: nil)
        }

        override func mouseUp(with event: NSEvent) {
            grab = nil
        }

        override func mouseDragged(with event: NSEvent) {
            guard let grab, let url, let image else { return }
            let point = convert(event.locationInWindow, from: nil)
            let dx = point.x - grab.x, dy = point.y - grab.y
            guard hypot(dx, dy) >= 3, let writer = ServerAppDrag.pasteboardItem(for: url) else { return }
            self.grab = nil
            let item = NSDraggingItem(pasteboardWriter: writer)
            item.setDraggingFrame(bounds.offsetBy(dx: dx, dy: dy), contents: image)
            NSApp.preventWindowOrdering()
            _ = beginDraggingSession(with: [item], event: event, source: self)
        }

        func draggingSession(_ session: NSDraggingSession,
                             sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
            ServerAppDrag.operations(for: context)
        }
    }
}
