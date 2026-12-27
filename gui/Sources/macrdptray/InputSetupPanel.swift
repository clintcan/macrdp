import AppKit
import SwiftUI

/// An explicit click is the only clipboard write. The file picker wants a
/// plain POSIX path, including spaces, not the file URL used by a drag.
struct CopyServerPath: View {
    let url: URL
    @State private var copied: Bool?

    static func copy(_ url: URL, to board: NSPasteboard) -> Bool {
        guard url.isFileURL, url.lastPathComponent == "macrdp.app" else { return false }
        board.clearContents()
        return board.setString(url.path, forType: .string)
    }

    private var title: String {
        guard let copied else { return L("Copy Path") }
        return copied ? L("Copied") : L("Couldn’t copy path")
    }

    var body: some View {
        Button(title) { copied = Self.copy(url, to: .general) }
            .help(url.path)
            .task(id: copied) {
                guard copied != nil else { return }
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                if !Task.isCancelled { copied = nil }
            }
    }
}

/// The steps stay readable while System Settings is frontmost. No automation,
/// window inspection or Accessibility grant for the controller is needed.
struct InputSetupSteps: View {
    @ObservedObject var model: SetupModel
    @ObservedObject private var language = AppLanguage.shared

    private func step<Content: View>(_ number: Int, _ title: String,
                                     @ViewBuilder content: () -> Content) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Text(String(number)).font(.callout.bold()).foregroundColor(.accentColor)
                .frame(width: 20, height: 20)
                .background(Color.accentColor.opacity(0.12), in: Circle())
            VStack(alignment: .leading, spacing: 5) {
                Text(title).font(.headline)
                content()
            }
            .font(.callout)
            .fixedSize(horizontal: false, vertical: true)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 4) {
                Text(L("System Settings → Privacy & Security"))
                    .font(.callout).foregroundStyle(.secondary)
                Text(model.layout.inputTitle).font(.title3.bold())
            }
            Divider()
            step(1, model.inputRestricted ? L("Review macrdp.app") : L("Add macrdp.app")) {
                if model.inputRestricted {
                    Text(L("Already listed? Review macrdp with ⓘ. If needed, remove it with − and add it again with +."))
                } else {
                    Text(LocalizedStringKey(L("Click + and choose macrdp under Recently Requested.")))
                }
                if let url = model.appURL {
                    HStack(alignment: .center, spacing: 10) {
                        ServerAppDrag(url: url, filePicker: true)
                            .id(language.choice)
                            .frame(width: 60, height: 60)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(LocalizedStringKey(L("If missing, click + → Choose App… and drag this icon into the file picker.")))
                            CopyServerPath(url: url).buttonStyle(.link)
                        }
                    }
                }
            }
            step(2, L("Choose the scope")) {
                Text(LocalizedStringKey(L("Choose Apps limits control to selected apps and may block remote input.")))
                Text(LocalizedStringKey(L("For full desktop control, choose Override System Protections only if you trust macrdp with your entire Mac and all its data.")))
            }
            step(3, L("Review and confirm")) {
                Text(LocalizedStringKey(L("Scroll through the warnings. If you agree, confirm each one, click Allow System & App Protection Override and authenticate.")))
            }
        }
        .padding(16)
        .frame(width: 338, alignment: .leading)
        .environment(\.locale, Locale(identifier: language.effective.rawValue))
        .background(Color(nsColor: .windowBackgroundColor))
    }
}

final class InputSetupPanel: NSPanel {
    private weak var controller: AppController?

    init(model: SetupModel) {
        controller = model.controller
        let screen = NSApp.keyWindow?.screen ?? NSScreen.main
        let host = NSHostingController(rootView: InputSetupSteps(model: model))
        super.init(contentRect: .zero, styleMask: [.titled, .closable, .utilityWindow, .nonactivatingPanel],
                   backing: .buffered, defer: false)
        title = "macrdp.app"
        isReleasedWhenClosed = false
        isFloatingPanel = true
        hidesOnDeactivate = false
        becomesKeyOnlyIfNeeded = true
        isMovableByWindowBackground = true
        contentViewController = host
        setContentSize(host.view.fittingSize)
        if let bounds = screen?.visibleFrame {
            setFrameTopLeftPoint(NSPoint(x: bounds.minX + 12, y: bounds.maxY - 12))
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(updateVisibility(_:)),
            name: NSWorkspace.didActivateApplicationNotification, object: nil)
        updateVisibility(nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not supported") }

    @objc private func updateVisibility(_ notification: Notification?) {
        // Hide for other apps (including an authentication dialog). If
        // Settings comes back after authentication, restore the same panel.
        let app = notification?.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
        if (app ?? NSWorkspace.shared.frontmostApplication)?.bundleIdentifier == "com.apple.systempreferences" {
            orderFrontRegardless()
        } else {
            orderOut(nil)
        }
    }

    override func close() {
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        if controller?.inputPanel === self { controller?.inputPanel = nil }
        super.close()
    }
}
