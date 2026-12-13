import AppKit
import SwiftUI

enum FirstLaunch {
    static let shownKey = "didShowFirstLaunchWelcome"

    // RunAtLoad already starts a bootstrapped agent. Never kill the process
    // presenting the first system prompt. Only Restart needs a forced launch.
    static func startArguments(service: String, running: Bool, reloaded: Bool) -> [String] {
        running && !reloaded ? ["kickstart", "-k", service] : ["kickstart", service]
    }

    static func shouldShow(alreadyShown: Bool, agentInstalled: Bool) -> Bool {
        !alreadyShown && !agentInstalled
    }
}

enum SetupText {
    static var guide: String { "Setup Guide…" }
    static var attention: String { "Check permissions" }
}

extension AppController {
    func showFirstLaunchWelcomeIfNeeded() {
        let defaults = UserDefaults.standard
        // A stopped but already installed service is also an upgrade.
        let installed = FileManager.default.fileExists(atPath: plistURL.path) || agentState().loaded
        let show = FirstLaunch.shouldShow(
            alreadyShown: defaults.bool(forKey: FirstLaunch.shownKey), agentInstalled: installed)
        if show || installed { defaults.set(true, forKey: FirstLaunch.shownKey) }
        if show { showSetupGuide() }
    }

    @objc func showSetupGuide() {
        if setupWindowController == nil {
            setupWindowController = SetupWindowController(model: setupModel)
        }
        setupWindowController?.show()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        // A different window (or a minimized guide) must not swallow an explicit reopen.
        showSetupGuide()
        return false
    }

    var showsPermissions: Bool {
        setupWindowController != nil || settingsWindowController?.model.section == .advanced
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        if showsPermissions { setupModel.returnedFromSettings() }
    }
}

final class SetupWindowController: NSWindowController, NSWindowDelegate {
    let model: SetupModel

    init(model: SetupModel) {
        self.model = model
        let host = NSHostingController(rootView: SetupGuide(model: model))
        let window = NSWindow(contentViewController: host)
        window.styleMask = [.titled, .closable, .miniaturizable]
        window.title = "Set up macrdp"
        window.isReleasedWhenClosed = false
        window.setContentSize(host.view.fittingSize)
        window.center()
        super.init(window: window)
        window.delegate = self
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not supported") }

    func show() {
        model.request(.check)
        if window?.isMiniaturized == true { window?.deminiaturize(nil) }
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    // Leave the drag source exposed beside System Settings, including on
    // laptops where an app opened in the middle can cover the entire guide.
    func leaveIconVisible() {
        guard let window, let frame = window.screen?.visibleFrame else { return }
        window.setFrameOrigin(NSPoint(x: frame.minX + 12, y: window.frame.minY))
    }

    func windowWillClose(_ notification: Notification) {
        let app = model.controller
        app.setupWindowController = nil
        if !app.showsPermissions { model.dismissed() }
        if app.settingsWindowController == nil {
            NSApp.setActivationPolicy(.accessory)
        }
    }
}

/// The guide and Advanced share one request queue. The helper never calls
/// capture or Accessibility APIs. Only the active LaunchAgent knows its grants.
final class SetupModel: ObservableObject {
    unowned let controller: AppController
    let store: PermissionStore
    @Published var appURL: URL?
    @Published var pid: Int?
    @Published var authBlocked = false
    @Published var snapshot: PermissionSnapshot?
    enum Notice: Equatable {
        case unavailable, timedOut, settingsUnavailable

        var message: String {
            switch self {
            case .settingsUnavailable:
                return "Open System Settings → Privacy & Security manually and enable macrdp."
            case .unavailable: return "Check that the server is running and try again."
            case .timedOut: return "Still waiting for the server. Check for a macOS prompt and try again."
            }
        }
    }
    @Published private var notice: Notice?
    var checkFailed: Bool { snapshot?.freshCheckFailed == true }
    var note: String? {
        if let notice { return notice.message }
        if checkFailed && !waiting {
            return "Couldn’t verify the new permissions. Check again or restart the server when you can disconnect."
        }
        return nil
    }
    @Published private var queue = PermissionQueue()
    var waiting: Bool { queue.waiting }
    private var awaitingSettings = false
    private var deadline = Date.distantPast

    init(controller: AppController) {
        self.controller = controller
        self.store = PermissionStore(directory: controller.configURL.deletingLastPathComponent())
    }

    var running: Bool { pid != nil && !authBlocked }
    var granted: Bool { snapshot?.screen == true && snapshot?.accessibility == true }
    var needsRestart: Bool { snapshot?.restartNeeded == true }

    func refresh() { refresh(pid: controller.agentState().pid) }

    func refresh(pid newPID: Int?) {
        if pid != newPID {
            queue = PermissionQueue()
            awaitingSettings = false
            notice = nil
            pid = newPID
        }
        let blocked = newPID != nil && controller.authStatus() != nil
        if blocked != authBlocked { authBlocked = blocked }
        let found = controller.locateServerApp()
        if appURL != found { appURL = found }
        let status = store.read(pid: newPID)
        if snapshot != status { snapshot = status }
        if let status, queue.id == status.requestID {
            complete(status.requestID)
        }
    }

    func dismissed() {
        // Keep the in-flight ID until it is acknowledged. Reopening a
        // window must not overwrite a manual request in the server inbox.
        awaitingSettings = false
        notice = nil
    }

    func canRequest(_ action: PermissionAction) -> Bool {
        guard running, let snapshot, snapshot.pid == pid, !waiting else { return false }
        switch action {
        case .check: return true
        case .screen: return !snapshot.screen && !checkFailed
        case .accessibility: return !snapshot.accessibility && !checkFailed
        }
    }

    func request(_ action: PermissionAction) {
        // "Ask Again" must always have a visible effect, including during
        // server-side throttling or after macOS stops showing system sheets.
        // Plain Recheck never opens Settings and never requests a permission.
        defer { if action != .check { openPrivacy(action) } }
        refresh()
        if action == .check && queue.deferCheckIfBusy() { return }
        guard canRequest(action) else { return }
        do {
            let id = try store.request(action, pid: pid)
            queue.begin(id)
            notice = nil
            deadline = Date().addingTimeInterval(10)
            poll(id)
        } catch {
            notice = .unavailable
        }
    }

    private func complete(_ id: String, timedOut: Bool = false) {
        guard queue.id == id else { return }
        let followUp = queue.finish(id)
        if notice != .settingsUnavailable { notice = timedOut ? .timedOut : nil }
        // Returning to the app before the prompt is acknowledged must still
        // cause one new, silent observation. Never replay the original action.
        if followUp && controller.showsPermissions {
            request(.check)
        }
    }

    private func poll(_ id: String) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in
            guard let self, self.queue.id == id else { return }
            self.refresh()
            guard self.queue.id == id else { return }
            if Date() < self.deadline {
                self.poll(id)
            } else {
                self.complete(id, timedOut: true)
            }
        }
    }

    func openPrivacy(_ action: PermissionAction) {
        guard let url = action.privacyURL else { return }
        awaitingSettings = true
        controller.setupWindowController?.leaveIconVisible()
        if NSWorkspace.shared.open(url) {
            if notice == .settingsUnavailable { notice = nil }
        } else {
            notice = .settingsUnavailable
            if let privacy = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy") {
                NSWorkspace.shared.open(privacy)
            }
        }
    }

    func returnedFromSettings() {
        guard awaitingSettings else { return }
        awaitingSettings = false
        request(.check)
    }

    func start() {
        refresh()
        if authBlocked { controller.fixPassword() }
        else if pid == nil { controller.start() }
        refreshAfterStart()
    }

    func restart() {
        refresh()
        guard running, needsRestart || !granted else { return }
        let alert = NSAlert()
        alert.messageText = "Restart macrdp?"
        alert.informativeText = "Active clients will disconnect. Make sure you can finish setup on this Mac."
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Restart Server")
        guard alert.runModal() == .alertSecondButtonReturn else { return }
        controller.applyIfRunning()
        refreshAfterStart()
    }

    private func refreshAfterStart() {
        refresh()
        for delay in [1.0, 3.0] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in self?.refresh() }
        }
    }

    func showConnection() {
        controller.showSettings()
        controller.settingsWindowController?.model.section = .connection
    }
}
