import AppKit
import SwiftUI

// The tabbed Settings window opened by "Show macrdp…". A SwiftUI TabView hosted
// in a plain NSWindow (the status-bar item stays AppKit). While the window is
// open the app switches to a .regular activation policy so it behaves like a
// real app (Dock icon + reliable focus + a working Edit menu for the text
// fields); it drops back to .accessory (menu-bar-only) when the window closes.

final class SettingsWindowController: NSWindowController, NSWindowDelegate {
    let model: SettingsModel
    private let onClose: () -> Void

    init(controller: AppController, onClose: @escaping () -> Void) {
        self.model = SettingsModel(controller: controller)
        self.onClose = onClose
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 600, height: 580),
            styleMask: [.titled, .closable, .miniaturizable],
            backing: .buffered, defer: false)
        window.title = L("macrdp Settings")
        window.contentViewController = NSHostingController(rootView: SettingsView(model: model))
        window.isReleasedWhenClosed = false
        window.center()
        super.init(window: window)
        window.delegate = self
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not supported") }

    func show() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard model.isDirty else { return true }
        let a = NSAlert()
        a.messageText = L("Discard unsaved changes?")
        a.informativeText = L("Some settings haven't been applied yet. Close and discard them?")
        a.addButton(withTitle: L("Discard"))
        a.addButton(withTitle: L("Cancel"))
        return a.runModal() == .alertFirstButtonReturn
    }

    func windowWillClose(_ notification: Notification) {
        if model.controller.aboutWindowController == nil {
            NSApp.setActivationPolicy(.accessory)
        }
        onClose()
    }
}

// MARK: - Controller wiring

extension AppController {
    /// Open (or bring forward) the Settings window.
    @objc func showSettings() {
        if settingsWindowController == nil {
            settingsWindowController = SettingsWindowController(controller: self) { [weak self] in
                self?.settingsWindowController = nil
            }
        }
        settingsWindowController?.show()
    }

    /// Open the Settings window (if needed) and navigate it to a section — the
    /// action behind the main-menu "Section" items.
    @objc func selectSection(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String,
              let s = SettingsSection(rawValue: raw) else { return }
        showSettings()
        settingsWindowController?.model.section = s
    }

    /// A minimal main menu so the standard editing shortcuts (Cmd+C/V/X/Z/A) work
    /// in the window's text fields and Cmd+W/Cmd+Q behave. Rebuilt on language changes, it
    /// only shows while the app is .regular (the Settings window open).
    func installMainMenu() {
        let main = NSMenu()

        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: L("About macrdp"), action: #selector(showAbout), keyEquivalent: "")
        appMenu.addItem(languageMenuItem())
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: L("Hide macrdp"), action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: L("Quit macrdp Controller"), action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        let editItem = NSMenuItem()
        main.addItem(editItem)
        let editMenu = NSMenu(title: L("Edit"))
        editMenu.addItem(withTitle: L("Undo"), action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(withTitle: L("Redo"), action: Selector(("redo:")), keyEquivalent: "Z")
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: L("Cut"), action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: L("Copy"), action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: L("Paste"), action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: L("Select All"), action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu

        // Section menu — the same categories as the sidebar, navigable from the
        // menu bar (⌘1…⌘5). Each item drives SettingsModel.section.
        let sectionItem = NSMenuItem()
        main.addItem(sectionItem)
        let sectionMenu = NSMenu(title: L("Section"))
        for (i, s) in SettingsSection.allCases.enumerated() {
            let mi = NSMenuItem(
                title: s.title, action: #selector(selectSection(_:)),
                keyEquivalent: i < 9 ? String(i + 1) : "")
            mi.target = self
            mi.representedObject = s.rawValue
            sectionMenu.addItem(mi)
        }
        sectionItem.submenu = sectionMenu

        let windowItem = NSMenuItem()
        main.addItem(windowItem)
        let windowMenu = NSMenu(title: L("Window"))
        windowMenu.addItem(withTitle: L("Close"), action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowMenu.addItem(withTitle: L("Minimize"), action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowItem.submenu = windowMenu

        NSApp.mainMenu = main
    }
}

// MARK: - Sections

/// The settings categories — shown all-at-once in the sidebar AND as a "Section"
/// menu in the main menu bar (each drives `SettingsModel.section`).
enum SettingsSection: String, CaseIterable, Identifiable {
    case status, connection, display, media, advanced
    var id: String { rawValue }
    var title: String {
        switch self {
        case .status: return L("Status")
        case .connection: return L("Connection")
        case .display: return L("Display")
        case .media: return L("Media")
        case .advanced: return L("Advanced")
        }
    }
    var icon: String {
        switch self {
        case .status: return "gauge.medium"
        case .connection: return "network"
        case .display: return "display"
        case .media: return "play.rectangle"
        case .advanced: return "gearshape.2"
        }
    }
}

// MARK: - Root view

struct SettingsView: View {
    @ObservedObject var language = AppLanguage.shared
    @ObservedObject var model: SettingsModel
    /// Window content height; `--render-screenshots` raises it so a long
    /// section is drawn in full.
    var height: CGFloat = 560

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                // All categories visible at once (System-Settings-style sidebar).
                VStack(spacing: 0) {
                    List(SettingsSection.allCases, selection: Binding(
                        get: { model.section },
                        set: { if let s = $0 { model.section = s } })) { section in
                        Label(section.title, systemImage: section.icon).tag(section)
                    }
                    .listStyle(.sidebar)
                    Divider()
                    LanguagePicker()
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16).padding(.vertical, 12)
                }
                .frame(width: 176)

                Divider()

                detail.frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            Divider()

            HStack {
                status
                Spacer()
                Button(L("Revert")) { model.revert() }
                    .disabled(!model.isDirty)
                Button(L("Apply")) { model.apply() }
                    .keyboardShortcut("s", modifiers: .command)
                    .disabled(!model.isDirty)
            }
            .padding(12)
        }
        .frame(width: 660, height: height)
        .background(Color(nsColor: .windowBackgroundColor))
        .environment(\.locale, Locale(identifier: language.effective.rawValue))
        // Re-evaluate localized child views while keeping the same draft and section.
        .id(language.choice)
    }

    @ViewBuilder private var detail: some View {
        switch model.section {
        case .status: StatusView(model: model)
        case .connection: ConnectionTab(model: model)
        case .display: DisplayTab(model: model)
        case .media:
            // Video, audio and every redirection, in one scrolling form.
            Form {
                VideoTab(model: model)
                AudioTab(model: model)
                RedirectionTab(model: model)
            }
            .formStyle(.grouped)
        case .advanced:
            Form {
                InputTab(model: model)
                AdvancedTab(model: model)
                PermissionsTab(model: model)
            }
            .formStyle(.grouped)
        }
    }

    @ViewBuilder private var status: some View {
        if model.isDirty {
            Label(L("Unsaved changes — Apply to restart the server with them"),
                  systemImage: "pencil.circle")
                .font(.callout).foregroundColor(.secondary)
        } else if model.lastAppliedAt != nil {
            Label(model.serverRunning ? L("Applied — server restarted") : L("Applied (server not running)"),
                  systemImage: "checkmark.circle.fill")
                .font(.callout).foregroundColor(.secondary)
        } else {
            Text(model.serverRunning ? L("Server running") : L("Server stopped"))
                .font(.callout).foregroundColor(.secondary)
        }
    }
}

// MARK: - Tabs

private struct ConnectionTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section(L("Network")) {
                Toggle(L("Allow connections from the network"), isOn: Binding(
                    get: { model.allowNetwork },
                    set: { on in
                        if on {
                            let a = NSAlert()
                            a.messageText = L("Allow connections from the network?")
                            a.informativeText = L("macrdp will listen on all interfaces (0.0.0.0), so other devices on your network can connect. Access still requires TLS and your macOS account password — enable only on a network you trust.")
                            a.addButton(withTitle: L("Allow"))
                            a.addButton(withTitle: L("Cancel"))
                            NSApp.activate(ignoringOtherApps: true)
                            guard a.runModal() == .alertFirstButtonReturn else { return }
                        }
                        model.setAllowNetwork(on)
                    }))
                HStack {
                    Text(L("Listening on"))
                    Spacer()
                    Text(model.bindDisplay).foregroundColor(.secondary)
                }
                Text(L("Off = loopback only (127.0.0.1), reachable from this Mac only."))
                    .font(.caption).foregroundColor(.secondary)
                Toggle(L("Report connection quality to the client"),
                       isOn: model.boolBinding("NETWORK_AUTODETECT", default: true))
                Text(L("Measures round-trip time and bandwidth (a short burst at login, then small probes) and reports them to clients that show connection quality, such as mstsc and Windows App. Without it they can warn “Your network might be slow” on a fast network."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Account")) {
                Button(model.controller.hasKeychainPassword()
                    ? L("Change Account Password…") : L("Set Account Password…")) {
                    model.controller.setPassword()
                }
                Text(L("Your password is stored in the login Keychain. RDP clients sign in with your Mac account."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Quick setup")) {
                Button(L("Set Up Remote Desktop preset")) { model.applyRemoteDesktopPreset() }
                Text(L("Enable a headless virtual display, detach the physical screen and turn on H.264 and the app switcher. Review Display and Media, then click Apply."))
                    .font(.caption).foregroundColor(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct VideoTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        // Sections only: the Media or Advanced pane supplies the Form.
        Group {
            Section {
                Toggle(L("H.264 video (EGFX / AVC420)"), isOn: model.boolBinding("ENABLE_H264", default: true))
                Text(L("H.264 uses less bandwidth than legacy bitmaps. Clients without an H.264 decoder fall back automatically."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Bitrate")) {
                Stepper(value: Binding(
                    get: { Int(model.bitrateMbps) ?? 6 },
                    set: { model.setBitrate(String($0)) }), in: 1...50) {
                    Text(L("Ceiling %@ Mbps", model.bitrateMbps))
                }
                .disabled(!model.bool("ENABLE_H264", default: true))
                Toggle(L("Adaptive bitrate (lower under congestion)"), isOn: model.boolBinding("ADAPTIVE_BITRATE"))
                    .disabled(!model.bool("ENABLE_H264", default: true))
                Text(L("Adaptive bitrate lowers the H.264 bitrate under congestion and raises it back to the ceiling as the network clears."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section {
                Toggle(L("HiDPI capture (Retina pixels)"), isOn: model.boolBinding("HIDPI"))
                Text(L("Capture the main screen at Retina resolution for a sharper picture with about 4 times as many pixels. Use H.264 and a fast client. mstsc may lag at HiDPI."))
                    .font(.caption).foregroundColor(.secondary)
            }
        }
    }
}

private struct AudioTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        // Sections only: the Media or Advanced pane supplies the Form.
        Group {
            Section {
                Toggle(L("AAC audio"), isOn: model.boolBinding("ENABLE_AAC"))
                Text(L("Compresses forwarded audio as AAC-LC (~11× less bandwidth than PCM). Clients without AAC fall back to PCM. Adds ~40–50 ms latency, so it's off by default."))
                    .font(.caption).foregroundColor(.secondary)
            }
        }
    }
}

private struct DisplayTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section(L("Virtual display")) {
                Toggle(L("Headless virtual display"), isOn: model.boolBinding("VIRTUAL_DISPLAY"))
                Text(L("Use a virtual display for the remote desktop. The resolution below sets its initial size. By default the display adapts to the client’s resolution."))
                    .font(.caption).foregroundColor(.secondary)
                Picker(L("Resolution"), selection: Binding(
                    get: { model.resolution }, set: { model.setResolution($0) })) {
                    ForEach(AppController.resolutions, id: \.2) { w, h, label in
                        Text(label).tag("\(w)x\(h)")
                    }
                }
                .disabled(!model.bool("VIRTUAL_DISPLAY"))
                Toggle(L("Move windows to the remote session while connected"),
                       isOn: model.boolBinding("RESTORE_WINDOWS_ON_DISCONNECT"))
                    .disabled(!model.bool("VIRTUAL_DISPLAY"))
                Text(L("Windows move to the virtual display when a client connects and back to the Mac when it disconnects. You can skip Ctrl+Alt+G."))
                    .font(.caption).foregroundColor(.secondary)
                Toggle(L("Make the remote display the main one while connected"),
                       isOn: model.boolBinding("MAIN_DISPLAY_WHILE_CONNECTED"))
                    .disabled(!model.bool("VIRTUAL_DISPLAY") || model.primaryMode != "none")
                Text(L("The Dock, menu bar and new windows appear in the remote session. The Mac’s screen stays on as a second display. When the last client disconnects, the Mac’s screen becomes the main display again and windows return to it."))
                    .font(.caption).foregroundColor(.secondary)
                Toggle(L("Use all of the client's monitors (experimental)"),
                       isOn: model.boolBinding("MULTI_MONITOR"))
                    .disabled(!model.multiMonitorAllowed)
                Text(model.multiMonitorAllowed
                    ? L("Using multiple displays in mstsc or Windows App creates one virtual display per client screen at 1×. A single Retina display still uses 2× when HiDPI is enabled.")
                    : L("Needs the headless virtual display and “Keep local screen on” below."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Primary screen (while connected)")) {
                Picker(L("Physical panel"), selection: Binding(
                    get: { model.primaryMode }, set: { model.setPrimaryMode($0) })) {
                    Text(L("Keep local screen on")).tag("none")
                    Text(L("Detach — move apps to remote")).tag("detach")
                    Text(L("Blank — keep apps on Mac (lockable)")).tag("shield")
                    Text(L("Blank — keep apps on Mac (can't lock)")).tag("capture")
                }
                .pickerStyle(.radioGroup)
                Text(L("Detach/Blank auto-enable the virtual display. “Blank (can't lock)” uses capture — while engaged the Mac CANNOT be locked. “Blank (lockable)” shields with a black window and stays lockable."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Lock while away (experimental)")) {
                let headless = model.primaryMode != "none"
                Toggle(L("Lock the Mac when the last client disconnects"),
                       isOn: model.boolBinding("LOCK_ON_DISCONNECT"))
                    .disabled(!headless)
                Toggle(L("Unlock it automatically when a client reconnects"),
                       isOn: model.boolBinding("AUTO_UNLOCK"))
                    .disabled(!headless)
                if !headless {
                    Text(L("Needs one of the Detach/Blank modes above."))
                        .font(.caption).foregroundColor(.secondary)
                } else if model.bool("LOCK_ON_DISCONNECT") && !model.bool("AUTO_UNLOCK") {
                    Text(L("Without automatic unlock you'll need to be at the Mac to unlock it — a remote-only Mac would be unreachable once it locks."))
                        .font(.caption).foregroundColor(.orange)
                }
                Text(L("The screen saver starts about 25 seconds after you disconnect. In Lock Screen settings, set “Require password after screen saver begins” to Immediately to lock the Mac. Automatic unlock enters your password on the lock screen. Anyone at the Mac can then access your desktop."))
                    .font(.caption).foregroundColor(.secondary)
            }
        }
        .formStyle(.grouped)
    }
}

private struct InputTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        // Sections only: the Media or Advanced pane supplies the Form.
        Group {
            Section(L("Keyboard")) {
                Picker(L("Layout"), selection: model.stringBinding("KEYBOARD_LAYOUT", default: "")) {
                    ForEach(AppController.keyboardLayouts, id: \.0) { spec, label in
                        Text(label).tag(spec)
                    }
                }
                Text(L("The client layout is detected automatically. You can override it without changing the Mac’s input source."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Windows shortcuts")) {
                Toggle(L("Remap Ctrl → Cmd (copy/paste etc.)"), isOn: model.boolBinding("MAP_CTRL_TO_CMD"))
                if model.bool("MAP_CTRL_TO_CMD") {
                    ExcludeAppsView(model: model)
                }
            }
            Section(L("Mouse")) {
                Toggle(L("Reverse scroll direction"), isOn: model.boolBinding("REVERSE_SCROLL"))
                Text(L("For a Mac with natural scrolling on, if remote scrolling comes out backwards."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("App switching")) {
                Toggle(L("Option+Tab switches apps"), isOn: model.boolBinding("ALT_TAB_SWITCH"))
                Toggle(L("Option+Q quits apps"), isOn: model.boolBinding("ALT_Q_QUIT"))
                Toggle(L("App-switcher HUD overlay"), isOn: model.boolBinding("APP_SWITCHER_HUD"))
                Toggle(L("Un-minimize on Cmd+Tab"), isOn: model.boolBinding("UNMINIMIZE"))
            }
        }
    }
}

private struct ExcludeAppsView: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        let custom = model.excludeList().filter { bundle in
            !AppController.remapExcludeApps.contains { $0.0 == bundle }
        }
        Text(L("Keep Ctrl unmapped in these apps (e.g. editors with an embedded terminal, so Ctrl+C stays SIGINT). Standalone terminals are auto-excluded."))
            .font(.caption).foregroundColor(.secondary)
        ForEach(AppController.remapExcludeApps, id: \.0) { bundle, label in
            Toggle(label, isOn: Binding(
                get: { model.isExcluded(bundle) },
                set: { model.toggleExclude(bundle, $0) }))
        }
        ForEach(custom, id: \.self) { bundle in
            Toggle(bundle, isOn: Binding(
                get: { model.isExcluded(bundle) },
                set: { model.toggleExclude(bundle, $0) }))
        }
        HStack {
            Button(L("Add app…")) { model.addExcludeApp() }
            if !model.excludeList().isEmpty {
                Button(L("Clear list")) { model.setExcludeList([]) }
            }
        }
    }
}

private struct RedirectionTab: View {
    @ObservedObject var model: SettingsModel
    /// Bumped after an install/remove so the driver status is re-read.
    @State private var micRefresh = 0
    @State private var scardRefresh = 0
    var body: some View {
        // Sections only: the Media or Advanced pane supplies the Form.
        Group {
            Text(L("The connecting client must also opt in to each redirection."))
                .font(.caption).foregroundColor(.secondary)
            Section(L("Drive")) {
                Toggle(L("Drive redirection"), isOn: model.boolBinding("ENABLE_DRIVE_REDIRECTION"))
                Text(L("The client's drive mounts on the Mac as a real volume (read-write)."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Smart card")) {
                let status: AppController.SmartcardHandlerStatus = {
                    _ = scardRefresh
                    return model.controller.smartcardHandlerStatus()
                }()
                Toggle(L("Smart-card redirection"), isOn: model.boolBinding("ENABLE_SMARTCARD_REDIRECTION"))
                Button(status == .updateRequired ? L("Update smart-card handler…")
                           : L("Install smart-card handler…")) {
                    model.controller.installSmartcardHandler()
                    scardRefresh += 1
                }
                if status == .updateRequired {
                    Text(L("The installed handler is too old. Update it to use smart cards."))
                        .font(.caption)
                } else if status == .installed {
                    Text(L("Handler installed")).font(.caption)
                }
                Text(L("The handler must be installed once (needs admin + a USB trigger device)."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Camera")) {
                Toggle(L("Camera redirection"), isOn: model.boolBinding("ENABLE_CAMERA_REDIRECTION"))
                Button(L("Enable macrdp Camera…")) { model.controller.enableCameraRedirection() }
                Text(L("Presents the client's webcam as a “macrdp Camera” in Photo Booth / Zoom / FaceTime. The system extension must be enabled once."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Microphone")) {
                let status: AppController.MicDriverStatus = {
                    _ = micRefresh
                    return model.controller.micDriverStatus()
                }()
                Toggle(L("Microphone redirection"), isOn: model.boolBinding("ENABLE_MICROPHONE_REDIRECTION"))
                HStack {
                    Button(status == .updateAvailable ? L("Update macrdp Microphone…")
                               : L("Install macrdp Microphone…")) {
                        model.controller.installMicDriver()
                        micRefresh += 1
                    }
                    .disabled(status == .installed)
                    if status != .notInstalled {
                        Button(L("Remove…")) {
                            model.controller.removeMicDriver()
                            micRefresh += 1
                        }
                    }
                }
                Text(status == .notInstalled ? L("Driver not installed")
                        : status == .updateAvailable ? L("Driver installed. A newer version is available.")
                        : L("Driver installed"))
                    .font(.caption)
                Text(L("Use the client’s microphone as “macrdp Microphone” in Zoom, FaceTime and QuickTime. Installing the driver requires an administrator. Core Audio restarts, briefly interrupting sound. Other accounts on this Mac can listen to the live stream."))
                    .font(.caption).foregroundColor(.secondary)
            }
        }
    }
}

private struct AdvancedTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        // Sections only: the Media or Advanced pane supplies the Form.
        Group {
            Section(L("UDP multitransport")) {
                Toggle(L("Offer UDP multitransport"), isOn: model.boolBinding("ENABLE_UDP_MULTITRANSPORT"))
                Toggle(L("Move video onto UDP (experimental, clean link only)"), isOn: model.boolBinding("UDP_MIGRATE_EGFX"))
                    .disabled(!model.bool("ENABLE_UDP_MULTITRANSPORT"))
                Text(L("Moving video onto the reliable UDP tunnel helps on a clean, low-latency link. Under packet loss the picture can stall for a few seconds until it moves back to TCP. Auto-enables H.264. High-latency links never get UDP."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Diagnostics")) {
                Toggle(L("Live statistics endpoint"), isOn: model.boolBinding("STATS_ENDPOINT"))
                Text(L("Show live video bitrate, link RTT and frame rate in Status. Only your account can read the private socket. Nothing is written to disk. Click Apply to enable."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Local relay")) {
                Toggle(L("Accept connections from a local relay"), isOn: model.boolBinding("RELAY_SOCKET"))
                Text(L("A tunnel or reverse proxy on this Mac can forward connections and report each client’s real address for sign-in limits and the audit log. Only your account can access the private socket. Click Apply to enable."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section(L("Extra flags")) {
                TextField(L("Extra flags"), text: model.stringBinding("EXTRA_FLAGS"), prompt: Text(L("e.g. --bitrate 6")))
                Text(L("Passed verbatim to the server for anything not covered above."))
                    .font(.caption).foregroundColor(.secondary)
            }
            Section {
                Button(L("Edit config.env directly…")) { model.controller.editConfig() }
                Button(L("Open Logs")) { model.controller.openLogs() }
            }
        }
    }
}

private struct PermissionsTab: View {
    @ObservedObject var model: SettingsModel
    @State private var screen: Bool?
    @State private var accessibility: Bool?

    var body: some View {
        // Sections only: the Media or Advanced pane supplies the Form.
        Group {
            Section(L("Permissions")) {
                permRow(L("Screen Recording"), granted: screen) { model.controller.openScreenRecording() }
                permRow(L("Accessibility"), granted: accessibility) { model.controller.openAccessibility() }
                Button(L("Refresh status")) { refresh() }
                Text(L("Enable these permissions for macrdp.app. The controller reads their status from the server log."))
                    .font(.caption).foregroundColor(.secondary)
            }
        }
        .onAppear(perform: refresh)
    }

    private func refresh() {
        let ps = model.controller.permissionStatus()
        screen = ps.screen
        accessibility = ps.accessibility
    }

    @ViewBuilder private func permRow(_ name: String, granted: Bool?, open: @escaping () -> Void) -> some View {
        HStack {
            Text(name)
            Spacer()
            switch granted {
            case .some(true):
                Label(L("Granted"), systemImage: "checkmark.circle.fill").foregroundColor(.green)
            case .some(false):
                Label(L("Not granted"), systemImage: "xmark.circle.fill").foregroundColor(.red)
            case .none:
                Label(L("Unknown — open to grant"), systemImage: "questionmark.circle").foregroundColor(.secondary)
            }
            Spacer()
            Button(L("Open System Settings…"), action: open)
        }
    }
}

// MARK: - Status (live, read-only)

/// Process-level stats sampled from `ps` (no server change needed).
struct ServerStats {
    let running: Bool
    let pid: Int
    let uptime: String
    let rssMB: Double
    let cpu: Double
    let memPct: Double
    static let stopped = ServerStats(running: false, pid: 0, uptime: "", rssMB: 0, cpu: 0, memPct: 0)
}

/// The currently-connected RDP client, from `lsof` (established TCP on the RDP
/// port) + the server log's fingerprint line.
struct ConnectionInfo {
    let connected: Bool
    let ip: String?
    let name: String?
    let build: String?
    static let none = ConnectionInfo(connected: false, ip: nil, name: nil, build: nil)
}

/// Live H.264 telemetry from the server's opt-in stats endpoint.
struct LiveStats {
    let bitrateBps: Int
    let ceilingBps: Int
    let rttMs: Int
    let queueMs: Int
    let fps: Int
    let frames: Int
    let adaptive: Bool
}

private struct StatusView: View {
    @ObservedObject var model: SettingsModel
    @State private var stats: ServerStats = .stopped
    @State private var conn: ConnectionInfo = .none
    @State private var live: LiveStats?
    // Only ticks while this pane is on screen (subscription cancels on disappear).
    private let tick = Timer.publish(every: 2, on: .main, in: .common).autoconnect()

    var body: some View {
        Form {
            Section(L("Server")) {
                HStack {
                    Text(L("Status"))
                    Spacer()
                    Text(stats.running ? L("Running (PID %@)", String(stats.pid)) : L("Stopped"))
                        .foregroundColor(.secondary).textSelection(.enabled)
                    if stats.running {
                        Button(L("Restart")) { act { $0.restart() } }
                        Button(L("Stop")) { act { $0.stop() } }
                    } else {
                        Button(L("Start")) { act { $0.start() } }
                    }
                }
                if stats.running {
                    row(L("Uptime"), stats.uptime.isEmpty ? "—" : stats.uptime)
                    row(L("Memory"), L("%@ MB (%@% of RAM)", String(format: "%.0f", stats.rssMB),
                                         String(format: "%.1f", stats.memPct)))
                    row("CPU", String(format: "%.1f%%", stats.cpu))
                }
            }
            Section(L("Connection")) {
                if conn.connected {
                    row(L("Client"), conn.name ?? L("connected"))
                    if let ip = conn.ip { row(L("Address"), ip) }
                    if let b = conn.build { row(L("Windows build"), b) }
                } else {
                    Text(stats.running ? L("No client connected.") : L("Server not running."))
                        .foregroundColor(.secondary)
                }
            }
            if conn.connected {
                Section(L("Video (H.264)")) {
                    if let l = live {
                        row(L("Bitrate"), bitrateText(l))
                        row(L("Frame rate"), "\(l.fps) fps")
                        if l.rttMs > 0 { row(L("Link RTT"), "\(l.rttMs) ms") }
                        if l.adaptive { row(L("Standing queue"), "\(l.queueMs) ms") }
                        row(L("Frames sent"), "\(l.frames)")
                    } else {
                        Text(L("Turn on “Live statistics endpoint” in Advanced (then Apply) to see bitrate, link RTT and frame-rate here. Shown only over H.264."))
                            .font(.caption).foregroundColor(.secondary)
                    }
                }
            }
        }
        .formStyle(.grouped)
        .onAppear(perform: refresh)
        .onReceive(tick) { _ in refresh() }
    }

    /// Runs a menu action (start/stop/restart) and refreshes once the server
    /// has had a moment to change state.
    private func act(_ action: (AppController) -> Void) {
        action(model.controller)
        model.objectWillChange.send()
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { refresh() }
    }

    private func refresh() {
        // Gather off the main thread — serverStats/currentConnection/liveStats each
        // shell out (launchctl/ps/lsof/nc); doing that on the main thread every 2 s
        // would jank the UI. Publish the results back on main.
        let controller = model.controller
        DispatchQueue.global(qos: .utility).async {
            let s = controller.serverStats()
            let c = controller.currentConnection()
            let l = c.connected ? controller.liveStats() : nil
            DispatchQueue.main.async {
                stats = s
                conn = c
                live = l
            }
        }
    }

    private func bitrateText(_ l: LiveStats) -> String {
        let mbps = Double(l.bitrateBps) / 1_000_000
        if l.adaptive, l.ceilingBps > 0 {
            return L("%@ Mbps (ceiling %@)", String(format: "%.1f", mbps),
                     String(format: "%.0f", Double(l.ceilingBps) / 1_000_000))
        }
        return String(format: "%.1f Mbps", mbps)
    }

    private func row(_ key: String, _ value: String) -> some View {
        HStack {
            Text(key)
            Spacer()
            Text(value).foregroundColor(.secondary).textSelection(.enabled)
        }
    }
}

// MARK: - Stats gathering (controller-side, no server change)

/// Pull `client_name=…` / `client_build=…` style values out of a log line.
private func logCapture(_ line: String, _ pattern: String) -> String? {
    guard let r = line.range(of: pattern, options: .regularExpression) else { return nil }
    let m = String(line[r])
    if let eq = m.firstIndex(of: "=") { return String(m[m.index(after: eq)...]) }
    return m
}

extension AppController {
    /// Live RSS / CPU / uptime of the server process (via `ps`).
    func serverStats() -> ServerStats {
        guard let pid = agentState().pid else { return .stopped }
        let out = run("/bin/ps", ["-o", "rss=,%cpu=,etime=,%mem=", "-p", String(pid)])
        let f = out.stdout.split(whereSeparator: { $0 == " " || $0 == "\n" || $0 == "\t" }).map(String.init)
        guard f.count >= 4 else {
            return ServerStats(running: true, pid: pid, uptime: "—", rssMB: 0, cpu: 0, memPct: 0)
        }
        return ServerStats(
            running: true, pid: pid, uptime: f[2],
            rssMB: (Double(f[0]) ?? 0) / 1024, cpu: Double(f[1]) ?? 0, memPct: Double(f[3]) ?? 0)
    }

    /// The connected RDP client, if any (established TCP on the RDP port via
    /// `lsof`, with client name/build best-effort from the server log).
    func currentConnection() -> ConnectionInfo {
        guard let pid = agentState().pid else { return .none }
        let port = (readConfig()["BIND"] ?? "127.0.0.1:3390").split(separator: ":").last.map(String.init) ?? "3390"
        let out = run("/usr/sbin/lsof", ["-nP", "-p", String(pid), "-iTCP", "-sTCP:ESTABLISHED"])
        var ip: String?
        for raw in out.stdout.split(separator: "\n") {
            let line = String(raw)
            guard let arrow = line.range(of: "->") else { continue }
            // The RDP client connection is the one whose LOCAL endpoint is the RDP
            // port (loopback helper channels have other local ports).
            guard line[..<arrow.lowerBound].hasSuffix(":\(port)") else { continue }
            let host = line[arrow.upperBound...].split(separator: ":").first.map(String.init)
            if let h = host, h != "127.0.0.1", h != "::1", !h.isEmpty { ip = h; break }
        }
        guard let clientIP = ip else { return .none }
        var name: String?
        var build: String?
        for line in logTail() where line.contains("client fingerprint client_name=") {
            name = logCapture(line, #"client_name=(\S+)"#)   // later lines win
            build = logCapture(line, #"client_build=(\d+)"#)
        }
        return ConnectionInfo(connected: true, ip: clientIP, name: name, build: build)
    }

    /// Live H.264 telemetry from the server's opt-in stats endpoint (nil if it
    /// isn't enabled / not reachable): a Unix socket next to config.env that
    /// only this user can connect to. `nc -U` reads the single JSON line the
    /// server writes on connect; `-w 1` caps it if nothing is listening. Run
    /// directly, not through a shell, so the path is never interpolated.
    func liveStats() -> LiveStats? {
        let socket = configURL.deletingLastPathComponent().appendingPathComponent("stats.sock").path
        let out = run("/usr/bin/nc", ["-U", "-w", "1", socket])
        guard let data = out.stdout.data(using: .utf8),
              let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        func int(_ k: String) -> Int { (o[k] as? NSNumber)?.intValue ?? 0 }
        func bool(_ k: String) -> Bool { (o[k] as? NSNumber)?.boolValue ?? false }
        return LiveStats(
            bitrateBps: int("bitrate_bps"), ceilingBps: int("ceiling_bps"),
            rttMs: int("rtt_ms"), queueMs: int("queue_delay_ms"),
            fps: int("fps"), frames: int("frames_sent"), adaptive: bool("adaptive"))
    }
}
