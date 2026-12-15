import AppKit
import SwiftUI

// The standard About panel takes a snapshot of its icon and credits. Keep the
// visible panel in sync with the controller's language, appearance and status.
struct AboutView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject private var language = AppLanguage.shared
    let loaded: Bool
    let pid: Int?

    init(loaded: Bool, pid: Int?) {
        self.loaded = loaded
        self.pid = pid
    }

    private var status: String {
        if let pid { return L("Server running (PID %@)", String(pid)) }
        return loaded ? L("Server installed and stopped") : L("Server not installed")
    }

    var body: some View {
        VStack(spacing: 14) {
            Image(nsImage: AdaptiveAppIcon.image(for: Bundle.main.bundleURL, dark: colorScheme == .dark))
                .resizable().scaledToFit().frame(width: 88, height: 88)
                .accessibilityHidden(true)
            VStack(spacing: 4) {
                Text("macrdp").font(.title.weight(.semibold))
                Text(L("Version %@", Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "—"))
                    .font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
            }
            Text(L("Native RDP server for macOS.\n\nRDP clients connect over TLS to your Mac and get the desktop with keyboard, mouse, clipboard and audio, plus optional H.264 video, headless virtual displays, and drive, smart-card, camera and USB redirection."))
                .font(.callout).multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
                .frame(minHeight: 114)
            Divider()
            HStack(spacing: 6) {
                Image(systemName: pid != nil ? "checkmark.circle.fill" : "circle")
                    .foregroundColor(pid != nil ? .green : .secondary)
                    .accessibilityHidden(true)
                Text(status).font(.callout).textSelection(.enabled)
            }
        }
        .padding(.horizontal, 28).padding(.vertical, 22)
        .frame(width: 380)
        .id(language.choice)
        .background(Color(nsColor: .windowBackgroundColor))
    }
}

final class AboutWindowController: NSWindowController, NSWindowDelegate {
    private unowned let controller: AppController
    private let host: NSHostingController<AboutView>

    init(controller: AppController, loaded: Bool, pid: Int?) {
        self.controller = controller
        let host = NSHostingController(rootView: AboutView(loaded: loaded, pid: pid))
        self.host = host
        let window = NSWindow(contentViewController: host)
        window.styleMask = [.titled, .closable, .miniaturizable]
        window.title = L("About macrdp")
        window.isReleasedWhenClosed = false
        window.setContentSize(host.view.fittingSize)
        window.center()
        super.init(window: window)
        window.delegate = self
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not supported") }

    func update(loaded: Bool, pid: Int?) {
        guard host.rootView.loaded != loaded || host.rootView.pid != pid else { return }
        host.rootView = AboutView(loaded: loaded, pid: pid)
    }

    func windowWillClose(_ notification: Notification) {
        if controller.settingsWindowController == nil && controller.setupWindowController == nil {
            NSApp.setActivationPolicy(.accessory)
        }
        controller.aboutWindowController = nil
    }
}

extension AppController {
    @objc func showAbout() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        let state = agentState()
        if let aboutWindowController {
            aboutWindowController.update(loaded: state.loaded, pid: state.pid)
        } else {
            self.aboutWindowController = AboutWindowController(controller: self, loaded: state.loaded, pid: state.pid)
        }
        aboutWindowController?.window?.makeKeyAndOrderFront(nil)
    }
}
