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
    static var guide: String { L("Setup Guide…") }
    static var attention: String { L("Check permissions") }
}

extension AppController {
    func showFirstLaunchWelcomeIfNeeded() {
        let defaults = UserDefaults.standard
        // A stopped but already installed service is also an upgrade.
        let installed = FileManager.default.fileExists(atPath: plistURL.path) || agentState().loaded
        let show = FirstLaunch.shouldShow(
            alreadyShown: defaults.bool(forKey: FirstLaunch.shownKey), agentInstalled: installed)
        if show || installed { defaults.set(true, forKey: FirstLaunch.shownKey) }
        openController(firstUse: show)
    }

    @objc func openControllerWindow() { openController(firstUse: false) }

    private func openController(firstUse: Bool) {
        setupModel.refresh()
        let report = setupModel.running ? setupModel.snapshot : nil
        switch PermissionFlow.destination(firstUse: firstUse, report: report, suppressed: setupModel.suppressed) {
        case .guide:
            setupModel.presentAutomaticGuide()
        case .connection:
            setupModel.showConnection()
            if setupModel.canRequest(.check) { setupModel.request(.check) }
        }
    }

    @objc func settingsClosed(_ notification: Notification) {
        guard let app = notification.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication,
              app.bundleIdentifier == "com.apple.systempreferences" else { return }
        setupModel.request(.check)
    }

    @objc func showSetupGuide() {
        if setupWindowController == nil {
            setupWindowController = SetupWindowController(model: setupModel)
        }
        setupWindowController?.show()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openControllerWindow()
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
        window.title = L("Set Up macrdp")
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
        model.guideClosed()
        app.setupWindowController = nil
        if !app.showsPermissions { model.dismissed() }
        if app.settingsWindowController == nil && app.aboutWindowController == nil {
            NSApp.setActivationPolicy(.accessory)
        }
    }
}

/// The guide and Advanced share one request queue. The helper never calls
/// capture or Accessibility APIs. Only the active LaunchAgent knows its grants.
final class SetupModel: ObservableObject {
    unowned let controller: AppController
    let store: PermissionStore
    let layout: PermissionLayout
    @Published var appURL: URL?
    @Published var pid: Int?
    @Published var authBlocked = false
    @Published var snapshot: PermissionSnapshot?
    enum Notice: Equatable {
        case unavailable, timedOut, settingsUnavailable(PermissionAction)

        func message(layout: PermissionLayout) -> String {
            switch self {
            case .settingsUnavailable(let action):
                return L("Open Privacy & Security → %@ manually.",
                         action == .screen ? layout.screenTitle : layout.inputTitle)
            case .unavailable: return L("Check that the server is running and try again.")
            case .timedOut: return L("Still waiting for the server. Check for a macOS prompt and try again.")
            }
        }
    }
    @Published private var notice: Notice?
    private var needsManualNavigation: Bool {
        if case .settingsUnavailable = notice { return true }
        return false
    }
    var checkFailed: Bool { snapshot?.freshCheckFailed == true }
    var inputRestricted: Bool { snapshot?.inputRestricted == true && !checkFailed }
    var inputUnverified: Bool {
        layout == .protectionOverride && snapshot?.accessibility == true && snapshot?.inputRestricted == nil
    }
    // A single user action can put the server in Recently Requested and
    // open the pane. Keep manual navigation available during a silent check.
    var offersInputSetup: Bool {
        layout == .protectionOverride && running && snapshot?.pid == pid &&
            snapshot?.accessibility == false && !inputRestricted && !checkFailed
    }
    var note: String? {
        if let notice { return notice.message(layout: layout) }
        if checkFailed && !waiting {
            return L("Couldn’t verify the new permissions. Check again or restart the server when you can disconnect.")
        }
        return nil
    }
    @Published private var queue = PermissionQueue()
    var waiting: Bool { queue.waiting }
    private var awaitingSettings = false
    private var deadline = Date.distantPast
    private var flow = PermissionFlow()
    private var nextCheck = Date.distantPast
    private var automaticGuide = false
    private var verifiedPID: Int?
    @Published private(set) var waitingForDisconnect = false
    var suppressed: Bool { UserDefaults.standard.bool(forKey: PermissionFlow.suppressKey) }

    func presentAutomaticGuide() {
        if let snapshot { _ = flow.observe(snapshot, suppressed: suppressed) }
        automaticGuide = true
        controller.showSetupGuide()
    }

    // Driven by the existing tray timer even when both windows are closed.
    // Only the server probes TCC, using its own signed executable.
    func monitor() {
        guard running, let report = snapshot, !waiting else { return }
        if flow.observe(report, suppressed: suppressed), controller.setupWindowController == nil {
            presentAutomaticGuide()
            return
        }
        let now = Date()
        let apply = flow.shouldRestart(report, now: now)
        if apply && verifiedPID == report.pid {
            // Never kick a different agent, an intentionally stopped service
            // or an active desktop. A stale report cannot authorize a restart.
            let busy = controller.hasActiveDesktop(pid: report.pid)
            if waitingForDisconnect != busy { waitingForDisconnect = busy }
            if busy { verifiedPID = nil; return }
            guard controller.agentState().pid == report.pid, store.read(pid: report.pid) == report else { return }
            verifiedPID = nil
            // The server owns the final decision, including the protected
            // interval after the TCP connection is already gone.
            request(.apply)
            return
        }
        if granted && !inputUnverified && !needsRestart && !checkFailed && !apply && report.captureRetryPending != true {
            if automaticGuide && controller.setupWindowController != nil {
                showConnection()
            }
        }
        let editing = NSWorkspace.shared.frontmostApplication?.bundleIdentifier == "com.apple.systempreferences"
        if now >= nextCheck && (apply || !granted || checkFailed || editing) && canRequest(.check) {
            nextCheck = now.addingTimeInterval(editing || controller.showsPermissions || apply ? 4 : 30)
            request(.check)
        }
    }

    init(controller: AppController, layout: PermissionLayout = .current) {
        self.controller = controller
        self.layout = layout
        self.store = PermissionStore(directory: controller.configURL.deletingLastPathComponent())
    }

    var permissionHint: String? {
        if let note { return note }
        if snapshot?.captureRetryPending == true {
            return L("Screen Recording will be verified on the next connection.")
        }
        if inputRestricted {
            return L("Global keyboard and mouse input is restricted. Review the access granted to macrdp.app.")
        }
        if inputUnverified && !needsRestart {
            return L("The server can’t verify global input. If the keyboard or mouse doesn’t work, review the scope in System Settings.")
        }
        if running, let report = snapshot, report.idleApply != true, needsRestart || !granted {
            return L("Automatic restart is unavailable. Restart the server manually after granting both permissions.")
        }
        if waitingForDisconnect && granted {
            return L("The server will restart after the remote session ends.")
        }
        if needsRestart && granted {
            return L("The server will restart automatically to apply access.")
        }
        if running && snapshot != nil && !granted {
            return L("The guide checks for changes automatically. If needed, the server restarts when idle.")
        }
        if waiting { return L("Waiting for the server to check access…") }
        return nil
    }

    var running: Bool { pid != nil && !authBlocked }
    var granted: Bool { snapshot?.screen == true && snapshot?.accessibility == true }
    var needsRestart: Bool { snapshot?.restartNeeded == true }

    func refresh() { refresh(pid: controller.agentState().pid) }

    func refresh(pid newPID: Int?) {
        if pid != newPID {
            queue = PermissionQueue()
            controller.inputPanel?.close()
            awaitingSettings = false
            notice = nil
            pid = newPID
            verifiedPID = nil
            waitingForDisconnect = false
            nextCheck = .distantPast
        }
        let blocked = newPID != nil && controller.authStatus() != nil
        if blocked != authBlocked { authBlocked = blocked }
        let found: URL?
        if let newPID {
            found = ServerBundle.running(pid: newPID)
        } else {
            found = controller.locateServerApp()
        }
        if appURL != found { appURL = found }
        let status = store.read(pid: newPID)
        if snapshot != status {
            if status?.restartNeeded != true { waitingForDisconnect = false }
            verifiedPID = nil
            snapshot = status
            if !layout.showsSteps(for: .accessibility, report: status) {
                controller.inputPanel?.close()
            }
        }
        if let status, queue.id == status.requestID {
            complete(status.requestID)
        }
    }

    func dismissed() {
        // Keep the in-flight ID until it is acknowledged. Reopening a
        // window must not overwrite a manual request in the server inbox.
        awaitingSettings = false
        controller.inputPanel?.close()
        notice = nil
    }

    func guideClosed() { automaticGuide = false }

    func canRequest(_ action: PermissionAction) -> Bool {
        guard running, let snapshot, snapshot.pid == pid, !waiting else { return false }
        switch action {
        case .check: return true
        case .apply: return snapshot.idleApply == true && granted && needsRestart && !checkFailed && snapshot.captureRetryPending != true
        case .screen: return !snapshot.screen && !checkFailed
        case .accessibility: return !snapshot.accessibility && !inputRestricted && !checkFailed
        }
    }

    func request(_ action: PermissionAction) {
        // "Ask Again" must always have a visible effect, including during
        // server-side throttling or after macOS stops showing system sheets.
        // Plain Recheck never opens Settings and never requests a permission.
        defer { if action.privacyURL != nil { openPrivacy(action) } }
        refresh()
        if action == .check && queue.deferCheckIfBusy() { return }
        if action == .accessibility && offersInputSetup && waiting {
            queue.deferInputSetupDuringCheck()
            return
        }
        submit(action)
    }

    private func submit(_ action: PermissionAction) {
        guard canRequest(action) else { return }
        do {
            let id = try store.request(action, pid: pid)
            if action == .apply, let pid { flow.attemptedRestart(pid: pid, now: Date()) }
            queue.begin(id, action: action)
            if !needsManualNavigation { notice = nil }
            deadline = Date().addingTimeInterval(10)
            poll(id)
        } catch {
            notice = .unavailable
        }
    }

    private func complete(_ id: String, timedOut: Bool = false) {
        guard queue.id == id else { return }
        let applying = queue.action == .apply
        let setup = queue.queuedInputSetup
        let followUp = queue.finish(id)
        if applying {
            verifiedPID = nil
            if let pid {
                flow.deferred(pid: pid)
                waitingForDisconnect = snapshot?.restartDeferred == true
            }
            nextCheck = Date().addingTimeInterval(5)
        } else if !timedOut && !checkFailed {
            verifiedPID = pid
            if nextCheck <= Date() { nextCheck = Date().addingTimeInterval(4) }
            DispatchQueue.main.async { [weak self] in self?.monitor() }
        }
        if !needsManualNavigation || granted {
            notice = timedOut ? .timedOut : nil
        }
        // Honor a single explicit Set Up click only for the same agent,
        // with the guide still open and a confirmed missing grant. The
        // settings pane is already open, so don't bring it forward again.
        if setup && !timedOut && controller.inputPanel != nil && offersInputSetup {
            submit(.accessibility)
        }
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
        guard action.privacyURL != nil else { return }
        awaitingSettings = true
        controller.inputPanel?.close()
        if layout.supportsDrag { controller.setupWindowController?.leaveIconVisible() }
        if layout.showsSteps(for: action, report: snapshot) {
            controller.inputPanel = InputSetupPanel(model: self)
        }
        if action.openPane(using: { NSWorkspace.shared.open($0) }) {
            if needsManualNavigation { notice = nil }
        } else {
            notice = .settingsUnavailable(action)
        }
    }

    func returnedFromSettings() {
        guard awaitingSettings else { return }
        awaitingSettings = false
        controller.inputPanel?.close()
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
        alert.messageText = L("Restart macrdp?")
        alert.informativeText = L("Active clients will disconnect. Make sure you can finish setup on this Mac.")
        alert.addButton(withTitle: L("Cancel"))
        alert.addButton(withTitle: L("Restart Server"))
        guard alert.runModal() == .alertSecondButtonReturn else { return }
        controller.applyIfRunning()
        refreshAfterStart()
    }

    private func refreshAfterStart() {
        refresh()
        for delay in [1.0, 3.0] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
                self?.refresh()
                self?.monitor()
            }
        }
    }

    func showConnection() {
        controller.setupWindowController?.close()
        controller.showSettings()
        controller.settingsWindowController?.model.section = .connection
    }
}
