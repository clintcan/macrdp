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
        window.title = "macrdp Settings"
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
        a.messageText = "Discard unsaved changes?"
        a.informativeText = "Some settings haven't been applied yet. Close and discard them?"
        a.addButton(withTitle: "Discard")
        a.addButton(withTitle: "Cancel")
        return a.runModal() == .alertFirstButtonReturn
    }

    func windowWillClose(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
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
    /// in the window's text fields and Cmd+W/Cmd+Q behave. Set once at launch; it
    /// only shows while the app is .regular (the Settings window open).
    func installMainMenu() {
        let main = NSMenu()

        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About macrdp", action: #selector(showAbout), keyEquivalent: "")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide macrdp", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit macrdp Controller", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        let editItem = NSMenuItem()
        main.addItem(editItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        editMenu.addItem(.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu

        // Section menu — the same categories as the sidebar, navigable from the
        // menu bar (⌘1…⌘5). Each item drives SettingsModel.section.
        let sectionItem = NSMenuItem()
        main.addItem(sectionItem)
        let sectionMenu = NSMenu(title: "Section")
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
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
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
        case .status: return "Status"
        case .connection: return "Connection"
        case .display: return "Display"
        case .media: return "Media"
        case .advanced: return "Advanced"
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
    @ObservedObject var model: SettingsModel
    /// Window content height; `--render-screenshots` raises it so a long
    /// section is drawn in full.
    var height: CGFloat = 560

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                // All categories visible at once (System-Settings-style sidebar).
                List(SettingsSection.allCases, selection: Binding(
                    get: { model.section },
                    set: { if let s = $0 { model.section = s } })) { section in
                    Label(section.title, systemImage: section.icon).tag(section)
                }
                .listStyle(.sidebar)
                .frame(width: 176)

                Divider()

                detail.frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            Divider()

            HStack {
                status
                Spacer()
                Button("Revert") { model.revert() }
                    .disabled(!model.isDirty)
                Button("Apply") { model.apply() }
                    .keyboardShortcut("s", modifiers: .command)
                    .disabled(!model.isDirty)
            }
            .padding(12)
        }
        .frame(width: 660, height: height)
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
            Label("Unsaved changes — Apply to restart the server with them",
                  systemImage: "pencil.circle")
                .font(.callout).foregroundColor(.secondary)
        } else if model.lastAppliedAt != nil {
            Label(model.serverRunning ? "Applied — server restarted" : "Applied (server not running)",
                  systemImage: "checkmark.circle.fill")
                .font(.callout).foregroundColor(.secondary)
        } else {
            Text(model.serverRunning ? "Server running" : "Server stopped")
                .font(.callout).foregroundColor(.secondary)
        }
    }
}

// MARK: - Tabs

private struct ConnectionTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section("Network") {
                Toggle("Allow connections from the network", isOn: Binding(
                    get: { model.allowNetwork },
                    set: { on in
                        if on {
                            let a = NSAlert()
                            a.messageText = "Allow connections from the network?"
                            a.informativeText = "macrdp will listen on all interfaces (0.0.0.0), so other "
                                + "devices on your network can connect. Access still requires TLS and your "
                                + "macOS account password — enable only on a network you trust."
                            a.addButton(withTitle: "Allow")
                            a.addButton(withTitle: "Cancel")
                            NSApp.activate(ignoringOtherApps: true)
                            guard a.runModal() == .alertFirstButtonReturn else { return }
                        }
                        model.setAllowNetwork(on)
                    }))
                HStack {
                    Text("Listening on")
                    Spacer()
                    Text(model.bindDisplay).foregroundColor(.secondary)
                }
                Text("Off = loopback only (127.0.0.1), reachable from this Mac only.")
                    .font(.caption).foregroundColor(.secondary)
                Toggle("Report connection quality to the client",
                       isOn: model.boolBinding("NETWORK_AUTODETECT", default: true))
                Text("Measures round-trip time and bandwidth (a short burst at login, then small "
                    + "probes) and reports them to clients that show connection quality, such as "
                    + "mstsc and Windows App. Without it they can warn “Your network might be "
                    + "slow” on a fast network.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Account") {
                Button(model.controller.hasKeychainPassword()
                    ? "Change Account Password…" : "Set Account Password…") {
                    model.controller.setPassword()
                }
                Text("Stored in your login Keychain; RDP clients authenticate against your Mac account.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Quick setup") {
                Button("Set Up Remote Desktop preset") { model.applyRemoteDesktopPreset() }
                Text("Stages a headless virtual display + detach the physical panel + H.264 + the "
                    + "app-switcher HUD. Review the Display and Media sections, then Apply.")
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
                Toggle("H.264 video (EGFX / AVC420)", isOn: model.boolBinding("ENABLE_H264", default: true))
                Text("Streams the screen as H.264 — far less bandwidth than legacy bitmaps. "
                    + "Recommended. Clients without an H.264 decoder fall back automatically.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Bitrate") {
                Stepper(value: Binding(
                    get: { Int(model.bitrateMbps) ?? 6 },
                    set: { model.setBitrate(String($0)) }), in: 1...50) {
                    Text("Ceiling: \(model.bitrateMbps) Mbps")
                }
                .disabled(!model.bool("ENABLE_H264", default: true))
                Toggle("Adaptive bitrate (lower under congestion)", isOn: model.boolBinding("ADAPTIVE_BITRATE"))
                    .disabled(!model.bool("ENABLE_H264", default: true))
                Text("The ceiling is the maximum. With Adaptive on, the server drops below it "
                    + "under congestion (thin/lossy link) and climbs back when it clears; on a "
                    + "clean link it stays at the ceiling. H.264 only.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section {
                Toggle("HiDPI capture (Retina pixels)", isOn: model.boolBinding("HIDPI"))
                Text("Captures the primary display at backing (Retina) resolution — crisper, ~4× the "
                    + "pixels. Best with H.264 and a fast client; mstsc can feel laggy at HiDPI.")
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
                Toggle("AAC audio", isOn: model.boolBinding("ENABLE_AAC"))
                Text("Compresses forwarded audio as AAC-LC (~11× less bandwidth than PCM). Clients "
                    + "without AAC fall back to PCM. Adds ~40–50 ms latency, so it's off by default.")
                    .font(.caption).foregroundColor(.secondary)
            }
        }
    }
}

private struct DisplayTab: View {
    @ObservedObject var model: SettingsModel
    var body: some View {
        Form {
            Section("Virtual display") {
                Toggle("Headless virtual display", isOn: model.boolBinding("VIRTUAL_DISPLAY"))
                Text("The display follows the client's size. Resolution is the fallback when resizing is disabled or the client supplies no size. Plain sessions remove the display on disconnect.")
                    .font(.caption).foregroundColor(.secondary)
                Picker("Resolution", selection: Binding(
                    get: { model.resolution }, set: { model.setResolution($0) })) {
                    ForEach(AppController.resolutions, id: \.2) { w, h, label in
                        Text(label).tag("\(w)x\(h)")
                    }
                }
                .disabled(!model.bool("VIRTUAL_DISPLAY"))
                Toggle("Move windows to the remote session while connected",
                       isOn: model.moveWindowsBinding)
                    .disabled(!model.bool("VIRTUAL_DISPLAY") || model.windowMoveRequired)
                Text(model.windowMoveRequired
                    ? "Detaching physical screens automatically moves windows to the remote display."
                    : "Gather windows on connect and return them to the Mac on disconnect. Even when off, macOS may move windows when the display disappears.")
                    .font(.caption).foregroundColor(.secondary)
                Toggle("Make the remote display the main one while connected",
                       isOn: model.boolBinding("MAIN_DISPLAY_WHILE_CONNECTED"))
                    .disabled(!model.bool("VIRTUAL_DISPLAY") || model.primaryMode != "none")
                Text("The Dock, menu bar and new windows appear remotely. Moving existing windows is optional. The Mac's screen stays on as a second display.")
                    .font(.caption).foregroundColor(.secondary)
                Toggle("Use all of the client's monitors (experimental)",
                       isOn: model.boolBinding("MULTI_MONITOR"))
                    .disabled(!model.multiMonitorAllowed)
                Text(model.multiMonitorAllowed
                    ? "A client using several monitors (mstsc “Use all my monitors”, Windows App’s "
                        + "multiple displays) gets one remote monitor per local one, each its own "
                        + "virtual display. Multi-monitor sessions run at 1x; with a HiDPI virtual "
                        + "display, one-monitor Retina clients still get a 2x desktop."
                    : "Needs the headless virtual display and “Keep local screen on” below.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Primary screen (while connected)") {
                Picker("Physical panel", selection: Binding(
                    get: { model.primaryMode }, set: { model.setPrimaryMode($0) })) {
                    Text("Keep local screen on").tag("none")
                    Text("Detach — move apps to remote").tag("detach")
                    Text("Blank (lockable)").tag("shield")
                    Text("Blank (can't lock)").tag("capture")
                }
                .pickerStyle(.radioGroup)
                Text("Detach/Blank auto-enable the virtual display. “Blank (can't lock)” uses capture — "
                    + "while engaged the Mac CANNOT be locked. “Blank (lockable)” shields with a black "
                    + "window and stays lockable.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Lock while away (experimental)") {
                let headless = model.primaryMode != "none"
                Toggle("Automatically lock the Mac on disconnect",
                       isOn: model.boolBinding("LOCK_ON_DISCONNECT"))
                    .disabled(!headless)
                Toggle("Automatically unlock the Mac on connection",
                       isOn: model.boolBinding("AUTO_UNLOCK"))
                    .disabled(!headless)
                if !headless {
                    Text("Needs one of the Detach/Blank modes above.")
                        .font(.caption).foregroundColor(.secondary)
                } else if !model.bool("LOCK_ON_DISCONNECT") {
                    if model.windowMoveRequired {
                        Toggle("Return windows to the Mac on disconnect", isOn: model.boolBinding("RESTORE_WINDOWS_ON_DISCONNECT"))
                    }
                    Text("After 2.5 s the Mac becomes usable without locking. Returning windows may expose them locally. An explicit window return removes the display if it is empty. You can disconnect a retained display from the menu.")
                        .font(.caption).foregroundColor(.orange)
                } else if !model.bool("AUTO_UNLOCK") {
                    Text("Make sure you can unlock the Mac manually before leaving it unattended.")
                        .font(.caption).foregroundColor(.orange)
                }
                if headless && model.bool("LOCK_ON_DISCONNECT") {
                    Text("The virtual display is removed after a confirmed lock (about 25 s by default). If locking fails, it stays attached and the Mac may be unlocked.")
                        .font(.caption).foregroundColor(.secondary)
                }
                Text("Only one client controls the Mac. Connecting or taking over does not trigger a lock. Automatic unlock only enters a password if the Mac is locked.")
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
            Section("Keyboard") {
                Picker("Layout", selection: model.stringBinding("KEYBOARD_LAYOUT", default: "")) {
                    ForEach(AppController.keyboardLayouts, id: \.0) { spec, label in
                        Text(label).tag(spec)
                    }
                }
                Text("Auto-detected from the client by default. Pick one to force it; the Mac's own "
                    + "input source is never changed.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Windows shortcuts") {
                Toggle("Remap Ctrl → Cmd (copy/paste etc.)", isOn: model.boolBinding("MAP_CTRL_TO_CMD"))
                if model.bool("MAP_CTRL_TO_CMD") {
                    ExcludeAppsView(model: model)
                }
            }
            Section("Mouse") {
                Toggle("Reverse scroll direction", isOn: model.boolBinding("REVERSE_SCROLL"))
                Text("For a Mac with natural scrolling on, if remote scrolling comes out backwards.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("App switching") {
                Toggle("Option+Tab switches apps", isOn: model.boolBinding("ALT_TAB_SWITCH"))
                Toggle("Option+Q quits apps", isOn: model.boolBinding("ALT_Q_QUIT"))
                Toggle("App-switcher HUD overlay", isOn: model.boolBinding("APP_SWITCHER_HUD"))
                Toggle("Un-minimize on Cmd+Tab", isOn: model.boolBinding("UNMINIMIZE"))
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
        Text("Keep Ctrl unmapped in these apps (e.g. editors with an embedded terminal, so Ctrl+C "
            + "stays SIGINT). Standalone terminals are auto-excluded.")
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
            Button("Add app…") { model.addExcludeApp() }
            if !model.excludeList().isEmpty {
                Button("Clear list") { model.setExcludeList([]) }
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
            Text("The connecting client must also opt in to each redirection.")
                .font(.caption).foregroundColor(.secondary)
            Section("Drive") {
                Toggle("Drive redirection", isOn: model.boolBinding("ENABLE_DRIVE_REDIRECTION"))
                Text("The client's drive mounts on the Mac as a real volume (read-write).")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Smart card") {
                let status: AppController.SmartcardHandlerStatus = {
                    _ = scardRefresh
                    return model.controller.smartcardHandlerStatus()
                }()
                Toggle("Smart-card redirection", isOn: model.boolBinding("ENABLE_SMARTCARD_REDIRECTION"))
                Button(status == .updateRequired ? "Update smart-card handler…"
                           : "Install smart-card handler…") {
                    model.controller.installSmartcardHandler()
                    scardRefresh += 1
                }
                if status == .updateRequired {
                    Text("Handler: installed, but too old for this macrdp — smart cards won't work until it's updated")
                        .font(.caption)
                } else if status == .installed {
                    Text("Handler: installed").font(.caption)
                }
                Text("The handler must be installed once (needs admin + a USB trigger device).")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Camera") {
                Toggle("Camera redirection", isOn: model.boolBinding("ENABLE_CAMERA_REDIRECTION"))
                Button("Enable macrdp Camera…") { model.controller.enableCameraRedirection() }
                Text("Presents the client's webcam as a “macrdp Camera” in Photo Booth / Zoom / "
                    + "FaceTime. The system extension must be enabled once.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Microphone") {
                let status: AppController.MicDriverStatus = {
                    _ = micRefresh
                    return model.controller.micDriverStatus()
                }()
                Toggle("Microphone redirection", isOn: model.boolBinding("ENABLE_MICROPHONE_REDIRECTION"))
                HStack {
                    Button(status == .updateAvailable ? "Update macrdp Microphone…"
                               : "Install macrdp Microphone…") {
                        model.controller.installMicDriver()
                        micRefresh += 1
                    }
                    .disabled(status == .installed)
                    if status != .notInstalled {
                        Button("Remove…") {
                            model.controller.removeMicDriver()
                            micRefresh += 1
                        }
                    }
                }
                Text(status == .notInstalled ? "Driver: not installed"
                        : status == .updateAvailable ? "Driver: installed — this macrdp bundles a newer one"
                        : "Driver: installed")
                    .font(.caption)
                if status != .notInstalled {
                    let sessionOnly: Bool? = {
                        _ = micRefresh
                        return model.controller.micSessionOnly()
                    }()
                    Toggle("Show “macrdp Microphone” only during a session", isOn: Binding(
                        get: { sessionOnly ?? false },
                        set: { model.controller.setMicSessionOnly($0); micRefresh += 1 }))
                        .disabled(sessionOnly == nil)
                    Text(sessionOnly == nil
                         ? "Update macrdp Microphone to use this."
                         : "Lists the device only while a client redirects its microphone or an app "
                           + "still records from it. Applies at once. Apps that list devices only at "
                           + "launch may need it picked again.")
                        .font(.caption).foregroundColor(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Text("Presents the client's microphone as “macrdp Microphone” in Zoom / FaceTime / "
                    + "QuickTime. The driver must be installed once (admin; Core Audio restarts, "
                    + "briefly interrupting sound). Other accounts on this Mac can listen to a live "
                    + "stream.")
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
            Section("UDP multitransport") {
                Toggle("Offer UDP multitransport", isOn: model.boolBinding("ENABLE_UDP_MULTITRANSPORT"))
                Toggle("Move video onto UDP (experimental, clean link only)", isOn: model.boolBinding("UDP_MIGRATE_EGFX"))
                    .disabled(!model.bool("ENABLE_UDP_MULTITRANSPORT"))
                Text("Moving video onto the reliable UDP tunnel helps on a clean, low-latency link. "
                    + "Under packet loss the picture can stall for a few seconds until it moves back "
                    + "to TCP. Auto-enables H.264. High-latency links never get UDP.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Diagnostics") {
                Toggle("Live statistics endpoint", isOn: model.boolBinding("STATS_ENDPOINT"))
                Text("Lets the Status tab show live video bitrate, link RTT and frame-rate. "
                    + "A private socket only your account can read; read-only, no disk writes. "
                    + "Takes effect after Apply.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Local relay") {
                Toggle("Accept connections from a local relay", isOn: model.boolBinding("RELAY_SOCKET"))
                Text("For a tunnel or reverse proxy running on this Mac: it forwards connections "
                    + "through a private socket and tells macrdp each client's real address, so "
                    + "sign-in limits and the audit log see the actual client. Only your account "
                    + "can use the socket. Takes effect after Apply.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section("Extra flags") {
                TextField("Extra flags", text: model.stringBinding("EXTRA_FLAGS"), prompt: Text("e.g. --bitrate 6"))
                Text("Passed verbatim to the server for anything not covered above.")
                    .font(.caption).foregroundColor(.secondary)
            }
            Section {
                Button("Edit config.env directly…") { model.controller.editConfig() }
                Button("Open Logs") { model.controller.openLogs() }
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
            Section("Permissions") {
                permRow("Screen Recording", granted: screen) { model.controller.openScreenRecording() }
                permRow("Accessibility", granted: accessibility) { model.controller.openAccessibility() }
                Button("Refresh status") { refresh() }
                Text("macrdp needs these grants (owned by the server binary, not this controller). "
                    + "Status is read from the server log.")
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
                Label("Granted", systemImage: "checkmark.circle.fill").foregroundColor(.green)
            case .some(false):
                Label("Not granted", systemImage: "xmark.circle.fill").foregroundColor(.red)
            case .none:
                Label("Unknown — open to grant", systemImage: "questionmark.circle").foregroundColor(.secondary)
            }
            Spacer()
            Button("Open System Settings…", action: open)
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
            Section("Server") {
                HStack {
                    Text("Status")
                    Spacer()
                    Text(stats.running ? "Running (pid \(stats.pid))" : "Stopped")
                        .foregroundColor(.secondary).textSelection(.enabled)
                    if stats.running {
                        Button("Restart") { act { $0.restart() } }
                        Button("Stop") { act { $0.stop() } }
                    } else {
                        Button("Start") { act { $0.start() } }
                    }
                }
                if stats.running {
                    row("Uptime", stats.uptime.isEmpty ? "—" : stats.uptime)
                    row("Memory", String(format: "%.0f MB  (%.1f%% of RAM)", stats.rssMB, stats.memPct))
                    row("CPU", String(format: "%.1f%%", stats.cpu))
                }
            }
            Section("Connection") {
                if conn.connected {
                    row("Client", conn.name ?? "connected")
                    if let ip = conn.ip { row("Address", ip) }
                    if let b = conn.build { row("Windows build", b) }
                } else {
                    Text(stats.running ? "No client connected." : "Server not running.")
                        .foregroundColor(.secondary)
                }
            }
            if conn.connected {
                Section("Video (H.264)") {
                    if let l = live {
                        row("Bitrate", bitrateText(l))
                        row("Frame rate", "\(l.fps) fps")
                        if l.rttMs > 0 { row("Link RTT", "\(l.rttMs) ms") }
                        if l.adaptive { row("Standing queue", "\(l.queueMs) ms") }
                        row("Frames sent", "\(l.frames)")
                    } else {
                        Text("Turn on “Live statistics endpoint” in Advanced (then Apply) to see "
                            + "bitrate, link RTT and frame-rate here. Shown only over H.264.")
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
            return String(format: "%.1f Mbps  (ceiling %.0f)", mbps, Double(l.ceilingBps) / 1_000_000)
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

// MARK: - Stats gathering + About (controller-side, no server change)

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

    /// The standard macOS About panel, populated with the app version + a short
    /// description + the live server status.
    @objc func showAbout() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?"
        let st = agentState()
        let statusLine: String
        if let pid = st.pid { statusLine = "Server: running (pid \(pid))" }
        else if st.loaded { statusLine = "Server: installed, stopped" }
        else { statusLine = "Server: not installed" }
        let body = "Native RDP server for macOS.\n\n"
            + "RDP clients connect over TLS to your Mac and get the desktop with keyboard, "
            + "mouse, clipboard and audio — plus optional H.264 video, headless virtual "
            + "displays, and drive / smart-card / camera / USB redirection.\n\n"
            + statusLine
        let opts: [NSApplication.AboutPanelOptionKey: Any] = [
            .applicationName: "macrdp",
            .applicationVersion: version,
            .credits: NSAttributedString(
                string: body,
                attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.labelColor]),
        ]
        NSApp.orderFrontStandardAboutPanel(options: opts)
    }
}
