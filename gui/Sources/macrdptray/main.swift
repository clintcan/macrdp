import AppKit
import CoreAudio
import OpenDirectory
import UniformTypeIdentifiers

// macrdp Controller: a menu-bar app that controls the macrdp LaunchAgent
// (label com.clintcan.macrdp, installed by packaging/install-launchagent.sh)
// and toggles flags in config.env. It is a *controller* — quitting it leaves
// the server running under launchd. It needs no TCC grants of its own (it only
// runs `launchctl`, opens URLs, and edits files in the user's own Library);
// the Screen Recording / Accessibility grants belong to the macrdp binary.

final class AppController: NSObject, NSApplicationDelegate, NSMenuDelegate {
    // Lazy so the controller can be instantiated for the headless --install-agent
    // path without touching the status bar (which needs a GUI app context).
    lazy var statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)

    /// The server's LaunchAgent label, derived from this controller's own bundle
    /// id by stripping the ".controller" suffix — so whatever BUNDLE_PREFIX the
    /// app was built with, the controller drives the matching agent. Falls back
    /// to the default prefix for unbundled `swift run` during development.
    let label: String = {
        if let bid = Bundle.main.bundleIdentifier, bid.hasSuffix(".controller") {
            return String(bid.dropLast(".controller".count))
        }
        return "com.clintcan.macrdp"
    }()

    var uid: String { String(getuid()) }
    var domain: String { "gui/\(uid)" }
    var service: String { "gui/\(uid)/\(label)" }

    var home: URL { FileManager.default.homeDirectoryForCurrentUser }
    var configURL: URL { home.appendingPathComponent("Library/Application Support/macrdp/config.env") }
    /// Written by the server when it can't start for want of a valid password
    /// (#266): line 1 is "wrong-password" or "no-password". The server waits
    /// instead of exiting, so this, not the log, is how the menu knows.
    var authStatusURL: URL { home.appendingPathComponent("Library/Application Support/macrdp/auth-status") }
    var logURL: URL { home.appendingPathComponent("Library/Logs/macrdp.log") }
    // The server owns + rotates macrdp.log itself; stderr (panics, pre-logging
    // startup errors) goes to a small separate file.
    var errLogURL: URL { home.appendingPathComponent("Library/Logs/macrdp.err.log") }
    var plistURL: URL { home.appendingPathComponent("Library/LaunchAgents/\(label).plist") }

    var timer: Timer?
    var appearanceObservation: NSKeyValueObservation?

    /// The tabbed Settings window (SettingsWindow.swift); nil while closed.
    var settingsWindowController: SettingsWindowController?
    // Reopen the same model if the user closes Settings during a restart.
    var pendingSettings: SettingsModel?
    var setupWindowController: SetupWindowController?
    var aboutWindowController: AboutWindowController?
    lazy var setupModel = SetupModel(controller: self)

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory) // menu-bar only, no Dock icon
        installMainMenu() // so the Settings window's text fields get edit shortcuts
        observeAppearanceAndLanguage()
        if let button = statusItem.button {
            button.image = NSImage(systemSymbolName: "display", accessibilityDescription: "macrdp")
            button.image?.isTemplate = true
        }
        let menu = NSMenu()
        menu.delegate = self          // menuNeedsUpdate rebuilds on every open
        statusItem.menu = menu
        rebuildMenu()
        refreshGlyph()
        timer = Timer.scheduledTimer(withTimeInterval: 5.0, repeats: true) { [weak self] _ in
            self?.refreshGlyph()
            self?.setupModel.monitor()
        }
        // Bring an installed agent's plist up to date (e.g. add ProcessType).
        // No reload: that would end a connected session. launchd reads the new
        // plist at the next login, or at the next Start/Restart.
        if FileManager.default.fileExists(atPath: plistURL.path),
           let serverApp = locateServerApp() {
            installLaunchAgent(serverApp: serverApp)
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(settingsClosed(_:)),
            name: NSWorkspace.didDeactivateApplicationNotification, object: nil)
        // Route explicit launches and reopens using the same permission report.
        DispatchQueue.main.async { [weak self] in
            self?.showFirstLaunchWelcomeIfNeeded()
            self?.offerSmartcardHandlerUpdateIfNeeded()
        }
    }

    // MARK: - Agent state

    /// (loaded, pid). loaded=false means the agent isn't bootstrapped at all;
    /// pid=nil while loaded means installed but not currently running.
    func agentState() -> (loaded: Bool, pid: Int?) {
        let out = run("/bin/launchctl", ["print", service])
        guard out.code == 0 else { return (false, nil) }
        if let r = out.stdout.range(of: #"pid = (\d+)"#, options: .regularExpression) {
            let pid = out.stdout[r].split(separator: "=").last
                .flatMap { Int($0.trimmingCharacters(in: .whitespaces)) }
            return (true, pid)
        }
        return (true, nil)
    }

    func refreshGlyph() {
        let st = agentState()
        aboutWindowController?.update(loaded: st.loaded, pid: st.pid)
        setupModel.refresh(pid: st.pid)
        let running = st.pid != nil
        // Dim the menu-bar icon when the server isn't running so state is
        // glanceable without opening the menu.
        let blocked = running && authStatus() != nil
        statusItem.button?.alphaValue = running && !blocked ? 1.0 : 0.4
        statusItem.button?.toolTip = serverTitle(st, blocked: blocked)
    }

    private func serverTitle(_ state: (loaded: Bool, pid: Int?), blocked: Bool) -> String {
        guard state.loaded else { return L("macrdp — not installed") }
        guard let pid = state.pid else { return L("macrdp — stopped") }
        return blocked
            ? L("macrdp — waiting for a valid password")
            : L("macrdp — running (pid %@)", String(pid))
    }

    // MARK: - Server status (parsed from the log)

    /// Last ~32 KB of the server log split into lines (oldest first).
    func logTail() -> [String] {
        guard let h = try? FileHandle(forReadingFrom: logURL) else { return [] }
        defer { try? h.close() }
        let size = (try? h.seekToEnd()) ?? 0
        let window: UInt64 = 32 * 1024
        try? h.seek(toOffset: size > window ? size - window : 0)
        let data = (try? h.readToEnd()) ?? Data()
        return (String(data: data, encoding: .utf8) ?? "")
            .split(separator: "\n", omittingEmptySubsequences: true).map(String.init)
    }

    /// Why the server is waiting for a password, from its auth-status file
    /// (nil when it isn't). Only meaningful while the server is running.
    func authStatus() -> String? {
        guard let text = try? String(contentsOf: authStatusURL, encoding: .utf8) else { return nil }
        let fromFile: Bool
        if case .file = passwordSource { fromFile = true } else { fromFile = false }
        switch text.split(separator: "\n").first.map(String.init) {
        case "wrong-password":
            return fromFile ? L("The password in the password file is wrong")
                : L("The password in the Keychain is wrong")
        case "no-password":
            return fromFile ? L("The password file can't be read")
                : L("No password in the Keychain")
        default: return nil
        }
    }

    /// Where the server reads its password, from the saved config.
    var passwordSource: PasswordSource {
        configPasswordSource(readConfig(), user: NSUserName())
    }

    /// The Keychain account the server reads (USERNAME, else this user).
    var keychainAccount: String {
        if case .keychain(let account) = passwordSource { return account }
        return NSUserName()
    }

    var usesKeychain: Bool {
        if case .keychain = passwordSource { return true }
        return false
    }

    /// Most recent error worth surfacing (auth failure / port in use / panic).
    func lastServerError() -> String? {
        for raw in logTail().reversed() {
            let line = raw.replacingOccurrences(
                of: "\u{1b}\\[[0-9;]*m", with: "", options: .regularExpression)
            if line.contains("authentication failed") { return L("Login failed — check the account password") }
            if line.contains("Address already in use") { return L("Port in use — another server is bound to :3390") }
            if line.contains("panicked") { return L("Server crashed — see Open Logs") }
        }
        return nil
    }

    // MARK: - Menu

    func menuNeedsUpdate(_ menu: NSMenu) { rebuildMenu() }

    func rebuildMenu() {
        guard let menu = statusItem.menu else { return }
        menu.removeAllItems()

        let st = agentState()
        let header = serverTitle(st, blocked: st.pid != nil && authStatus() != nil)
        let h = NSMenuItem(title: header, action: nil, keyEquivalent: "")
        h.isEnabled = false
        menu.addItem(h)
        // Surface a server error (auth/port/crash) right under the header so a
        // silent crash-loop isn't invisible.
        if st.pid == nil, let err = lastServerError() {
            let e = NSMenuItem(title: "⚠️ \(err)", action: nil, keyEquivalent: "")
            e.isEnabled = false
            menu.addItem(e)
        }
        if st.pid != nil, let why = authStatus() {
            let e = NSMenuItem(title: "⚠️ \(why)", action: nil, keyEquivalent: "")
            e.isEnabled = false
            menu.addItem(e)
            // A password file is the user's to fix; the server re-reads it.
            if usesKeychain {
                menu.addItem(item(L("Re-enter Password…"), #selector(fixPassword)))
            }
        }
        menu.addItem(.separator())

        // Show the tabbed Settings window (where all the config options now live).
        menu.addItem(item(L("Show macrdp…"), #selector(openControllerWindow)))
        let snapshot = setupModel.store.read(pid: st.pid)
        let setup = item(SetupText.guide, #selector(showSetupGuide))
        if let snapshot, !snapshot.screen || !snapshot.accessibility || snapshot.restartNeeded {
            setup.image = NSImage(systemSymbolName: "exclamationmark.circle", accessibilityDescription: SetupText.attention)
        }
        menu.addItem(setup)
        menu.addItem(languageMenuItem())
        menu.addItem(.separator())

        if let pending = pendingSettings {
            let title = pending.applyState == .saving ? L("Saving settings…") : L("Saved — restarting server…")
            menu.addItem(NSMenuItem(title: title, action: nil, keyEquivalent: ""))
        } else if st.pid != nil {
            if let pid = st.pid, let path = parkedDisplaySocket(pid: pid) {
                let release = item(L("Disconnect Virtual Display"), #selector(disconnectDisplay(_:)))
                release.representedObject = path
                release.tag = pid
                release.toolTip = L("Remaining windows may appear on the Mac.")
                menu.addItem(release)
            }
            menu.addItem(item(L("Stop"), #selector(stop)))
            menu.addItem(item(L("Restart"), #selector(restart)))
        } else {
            // Start self-installs the LaunchAgent + onboards the password on
            // first run, so it's always actionable (no Terminal step needed).
            menu.addItem(item(st.loaded ? L("Start") : L("Start (first run sets up)"), #selector(start)))
        }
        menu.addItem(.separator())
        menu.addItem(item(L("Quit Controller"), #selector(quit)))
    }

    func item(_ title: String, _ sel: Selector) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: sel, keyEquivalent: "")
        i.target = self
        return i
    }

    // Keep the exact offer from menu-open time. A later connection has
    // its own endpoint, even if it reuses the same display and server.
    func parkedDisplaySocket(pid: Int) -> String? {
        let dir = configURL.deletingLastPathComponent()
        guard let entries = try? FileManager.default.contentsOfDirectory(
            at: dir, includingPropertiesForKeys: [.contentModificationDateKey]) else { return nil }
        return Self.displayOffer(pid: pid, entries: entries)?.path
    }

    // A crash can leave an old socket behind, and PIDs can be recycled.
    // Never substitute a different offer after the menu has opened.
    nonisolated static func displayOffer(pid: Int, entries: [URL]) -> URL? {
        func timestamp(_ url: URL) -> Date {
            (try? url.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast
        }
        guard pid > 0 else { return nil }
        let candidates = entries.filter {
            let name = $0.lastPathComponent
            let prefix = "park-\(pid)-"
            guard name.hasPrefix(prefix), name.hasSuffix(".sock") else { return false }
            let nonce = name.dropFirst(prefix.count).dropLast(5)
            return (1...16).contains(nonce.count) && nonce.allSatisfy(\.isHexDigit)
        }.sorted { timestamp($0) > timestamp($1) }
        // Old servers publish nothing. A stale file alone is insufficient.
        // An empty connection is a probe and never sends the release byte.
        return candidates.first { withDisplayOffer($0.path, pid: pid) { _ in true } }
    }

    @objc func disconnectDisplay(_ sender: NSMenuItem) {
        guard let path = sender.representedObject as? String else { return }
        let pid = sender.tag
        DispatchQueue.global(qos: .userInitiated).async {
            let confirmed = AppController.requestDisplayRelease(path, pid: pid)
            DispatchQueue.main.async {
                guard confirmed else {
                    self.alert(style: .warning, L("Could not confirm virtual display disconnection"),
                               L("It may already have been removed or reused. Reopen the menu to check."))
                    return
                }
                self.statusItem.button?.title = " " + L("Virtual display disconnected")
                DispatchQueue.main.asyncAfter(deadline: .now() + 3) {
                    self.statusItem.button?.title = ""
                }
            }
        }
    }

    nonisolated private static func withDisplayOffer(_ path: String, pid: Int,
                                                    use: (Int32) -> Bool) -> Bool {
        guard pid > 0, !path.utf8.contains(0),
              let info = try? FileManager.default.attributesOfItem(atPath: path),
              info[.type] as? FileAttributeType == .typeSocket else { return false }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        let bytes = path.utf8CString
        guard bytes.count <= MemoryLayout.size(ofValue: address.sun_path) else { return false }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes.map { UInt8(bitPattern: $0) }) }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        defer { Darwin.close(fd) }
        guard fcntl(fd, F_SETFL, O_NONBLOCK) == 0 else { return false }
        var one: Int32 = 1
        guard setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size)) == 0 else { return false }
        let connected = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        var peer: pid_t = 0
        var length = socklen_t(MemoryLayout<pid_t>.size)
        guard connected == 0, getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &peer, &length) == 0,
              Int(peer) == pid else { return false }
        return use(fd)
    }

    nonisolated static func requestDisplayRelease(_ path: String, pid: Int,
                                                 timeoutMilliseconds: Int32 = 5000) -> Bool {
        withDisplayOffer(path, pid: pid) { fd in
            var request = UInt8(ascii: "R")
            guard Darwin.write(fd, &request, 1) == 1 else { return false }
            var response = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            var result: UInt8 = 0
            let timeout = min(5000, max(0, timeoutMilliseconds))
            return Darwin.poll(&response, 1, timeout) > 0
                && Darwin.read(fd, &result, 1) == 1 && result == UInt8(ascii: "Y")
        }
    }

    // MARK: - Actions

    @objc func start() {
        // Self-install on first run: locate the server app, onboard the Keychain
        // password, write + register the LaunchAgent — no Terminal step needed.
        guard let serverApp = locateServerApp() else {
            alert(style: .warning, L("Can't find macrdp.app"),
                  L("Move macrdp.app and macrdp Controller to /Applications or ~/Applications, then click Start again."))
            return
        }
        if usesKeychain && !hasKeychainPassword() {
            guard promptAndStorePassword() else { return } // user cancelled
        }
        ensureConfigExists()
        // An older plist (e.g. one without ProcessType) is brought up to date
        // here, where the user asked for a (re)start anyway. The launch-time
        // rewrite (applicationDidFinishLaunching) leaves launchd on its loaded
        // copy, so reload too when the loaded agent still runs as a daemon.
        loadAndStart(serverApp: serverApp)
        refreshGlyph()
        setupModel.monitor()
    }

    @objc func stop() {
        _ = run("/bin/launchctl", ["bootout", service])
        refreshGlyph()
    }

    @objc func restart() { start() }

    private func loadAndStart(serverApp: URL) {
        let changed = installLaunchAgent(serverApp: serverApp)
        let previous = agentState()
        let reload = previous.loaded && (changed || loadedAsDaemon())
        if reload { reloadAgent() } else { ensureLoaded() }
        _ = run("/bin/launchctl", FirstLaunch.startArguments(
            service: service, running: previous.pid != nil, reloaded: reload))
    }

    func ensureLoaded() {
        guard !agentState().loaded, FileManager.default.fileExists(atPath: plistURL.path) else { return }
        // `launchctl bootstrap` intermittently fails with EIO ("Bootstrap
        // failed: 5: Input/output error") right after a bootout; retry a few
        // times until the service registers.
        for _ in 0..<5 {
            _ = run("/bin/launchctl", ["bootstrap", domain, plistURL.path])
            if agentState().loaded { break }
            Thread.sleep(forTimeInterval: 0.5)
        }
        _ = run("/bin/launchctl", ["enable", service])
    }

    // MARK: - Headless entry (scripted/MDM deploy + testing)

    /// Runs the install logic without the GUI. `--print-paths` is side-effect
    /// free; `--install-agent` locates the server, writes + loads the agent
    /// (assumes the Keychain password is set separately for unattended deploys).
    func runHeadless(_ args: [String]) -> Int32 {
        if args.contains("--print-paths") {
            print("label:      \(label)")
            print("bind:       \(readConfig()["BIND"] ?? "127.0.0.1:3390")")
            print("server app: \(locateServerApp()?.path ?? "NOT FOUND")")
            print("plist:      \(plistURL.path)")
            print("config:     \(configURL.path)")
            print("log:        \(logURL.path)")
            switch passwordSource {
            case .keychain(let account):
                print("password:   Keychain (\(account)): \(hasKeychainPassword() ? "set" : "MISSING")")
            case .file(let path): print("password:   file \(path)")
            case .conflict: print("password:   PASSWORD_FILE and USE_KEYCHAIN=1 both set; the server won't start")
            case .other: print("password:   not from the Keychain or a file (USE_KEYCHAIN=0)")
            }
            return 0
        }
        guard let serverApp = locateServerApp() else {
            FileHandle.standardError.write(Data(
                "error: macrdp.app not found next to the controller or in /Applications\n".utf8))
            return 1
        }
        ensureConfigExists()
        loadAndStart(serverApp: serverApp)
        print("installed: \(plistURL.path) -> \(serverApp.path)")
        if usesKeychain && !hasKeychainPassword() {
            print("note: Keychain password not set — store it with:")
            print("  security add-generic-password -U -s macrdp -a \(keychainAccount) -w '<password>'")
        }
        return 0
    }

    // MARK: - Self-install

    /// Locate the server bundle (`macrdp.app`): next to this controller first
    /// (the usual case — both dragged into the same folder), then the standard
    /// install locations.
    func locateServerApp() -> URL? {
        let candidates = [
            Bundle.main.bundleURL.deletingLastPathComponent().appendingPathComponent("macrdp.app"),
            URL(fileURLWithPath: "/Applications/macrdp.app"),
            home.appendingPathComponent("Applications/macrdp.app"),
        ]
        let fm = FileManager.default
        return candidates.first {
            fm.fileExists(atPath: $0.appendingPathComponent("Contents/MacOS/macrdp").path)
        }
    }

    /// Write the LaunchAgent plist pointing at the located server's SIGNED
    /// binary, run directly with `--config` (the binary reads config.env
    /// itself). Mirrors packaging/install-launchagent.sh, in-process. Launching
    /// the signed Mach-O — not an unsigned wrapper script — gives macOS
    /// Background Task Management a stable identity to approve once.
    ///
    /// Writes only when the plist on disk differs, and returns whether it did.
    /// launchd keeps using the copy it loaded until the agent is loaded again,
    /// so a caller that wants the change now must reload (`reloadAgent`).
    @discardableResult
    func installLaunchAgent(serverApp: URL) -> Bool {
        let bin = serverApp.appendingPathComponent("Contents/MacOS/macrdp").path
        let old = NSDictionary(contentsOf: plistURL)
        // Keep the environment of an installed plist (a debug RUST_LOG, a
        // MACRDP_* tunable): rewriting an older plist must not reset it.
        let env = old?["EnvironmentVariables"] as? [String: String] ?? ["RUST_LOG": "info"]
        let dict: [String: Any] = [
            "Label": label,
            "ProgramArguments": [bin, "--config", configURL.path],
            "RunAtLoad": true,
            "KeepAlive": true,
            // Without a ProcessType, launchd starts the agent as a background
            // daemon (`launchctl print` shows `spawn type = daemon`), whose
            // threads macOS caps below the QoS macrdp asks for and whose timers
            // it coalesces. Interactive: the agent is what the remote user is
            // looking at, like an app.
            "ProcessType": "Interactive",
            // No StandardOutPath: the server writes + rotates macrdp.log itself
            // (a second writer would corrupt it / strand launchd on a rotated
            // inode). StandardErrorPath keeps panics + pre-logging stderr.
            "StandardErrorPath": errLogURL.path,
            "EnvironmentVariables": env,
        ]
        if let old, old.isEqual(to: dict) {
            return false
        }
        let fm = FileManager.default
        try? fm.createDirectory(at: plistURL.deletingLastPathComponent(),
                                withIntermediateDirectories: true)
        try? fm.createDirectory(at: logURL.deletingLastPathComponent(),
                                withIntermediateDirectories: true)
        guard let data = try? PropertyListSerialization.data(fromPropertyList: dict,
                                                             format: .xml, options: 0),
              (try? data.write(to: plistURL)) != nil else { return false }
        return true
    }

    /// Whether launchd has the agent loaded from a plist without
    /// `ProcessType` = `Interactive` (`spawn type = daemon`).
    func loadedAsDaemon() -> Bool {
        let out = run("/bin/launchctl", ["print", service])
        return out.code == 0 && out.stdout.contains("spawn type = daemon")
    }

    /// Load the agent again so launchd reads the plist on disk; a kickstart
    /// would restart it with the copy it already has.
    func reloadAgent() {
        if agentState().loaded { _ = run("/bin/launchctl", ["bootout", service]) }
        ensureLoaded()
    }

    // MARK: - Keychain password onboarding

    /// The server (run headless by launchd) reads its account password from the
    /// Keychain via the `security` CLI, so we write it the same way — keeping the
    /// item's access context as /usr/bin/security so no read-time prompt appears.
    func hasKeychainPassword() -> Bool {
        run("/usr/bin/security", ["find-generic-password", "-s", "macrdp", "-a", keychainAccount]).code == 0
    }

    @discardableResult
    func promptAndStorePassword() -> Bool {
        let account = keychainAccount
        let a = NSAlert()
        a.messageText = L("Enter your macOS account password")
        a.informativeText = L("macrdp uses your Mac account to verify RDP sign-ins. To start in the background, it stores your password in your login Keychain on this Mac only.")
        a.addButton(withTitle: L("Save"))
        a.addButton(withTitle: L("Cancel"))
        let field = NSSecureTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        field.placeholderString = L("Account password for %@", account)
        a.accessoryView = field
        a.window.initialFirstResponder = field
        NSApp.activate(ignoringOtherApps: true)
        guard a.runModal() == .alertFirstButtonReturn, !field.stringValue.isEmpty else { return false }
        // Check it before saving (#266): a mistyped password stored here used to
        // send the server into a restart loop of failed logins.
        if verifyAccountPassword(field.stringValue, account: account) == false {
            alert(style: .warning, L("That password isn't right"),
                  L("The password doesn't match the macOS account %@. Nothing was saved. Try again.", account))
            return promptAndStorePassword()
        }
        // Through stdin, never the arguments: every account can read another
        // user's process arguments with `ps` (GHSA-w8w5-9q5x-4v5p).
        if !storeKeychainPassword(service: "macrdp", account: account, password: field.stringValue) {
            alert(style: .critical, L("Couldn't save password"), L("Keychain returned an error."))
            return false
        }
        return true
    }

    @objc func setPassword() { promptAndStorePassword() }

    /// The server is waiting for a valid password: take a checked one, then
    /// restart the server once so it picks it up.
    @objc func fixPassword() {
        guard promptAndStorePassword() else { return }
        _ = run("/bin/launchctl", ["kickstart", "-k", service])
        refreshGlyph()
    }

    /// Check `password` against this Mac account through OpenDirectory (no
    /// command line, so it never shows in `ps`). true / false when the account
    /// answered; nil when it couldn't be checked, in which case the caller saves
    /// it anyway and the server's own check decides.
    func verifyAccountPassword(_ password: String, account: String) -> Bool? {
        do {
            let node = try ODNode(session: ODSession.default(), type: ODNodeType(kODNodeTypeAuthentication))
            let record = try node.record(withRecordType: kODRecordTypeUsers, name: account, attributes: nil)
            try record.verifyPassword(password)
            return true
        } catch let e as NSError where e.domain == ODFrameworkErrorDomain && e.code == Int(kODErrorCredentialsInvalid.rawValue) {
            return false
        } catch {
            return nil
        }
    }

    func alert(style: NSAlert.Style, _ message: String, _ info: String) {
        let a = NSAlert()
        a.alertStyle = style
        a.messageText = message
        a.informativeText = info
        a.addButton(withTitle: L("OK"))
        NSApp.activate(ignoringOtherApps: true)
        _ = a.runModal()
    }

    /// An attached USB device, for the smart-card trigger picker.
    struct UsbDevice {
        let vid: String // "0x2174" (4-digit lowercase hex)
        let pid: String // "0x2100"
        let label: String // human-readable name
    }

    /// Enumerate attached USB devices via `ioreg -a -r -c IOUSBHostDevice`, which
    /// emits an XML-plist array of device dicts (idVendor/idProduct as decimal
    /// ints, plus name strings). We deliberately use ioreg, NOT
    /// `system_profiler SPUSBDataType`: some USB-C devices (e.g. a Transcend
    /// ESD310C SSD — the dev trigger) are visible in ioreg but never appear in
    /// the SPUSBDataType tree, so a system_profiler-based picker silently misses
    /// them. install-ifd-handler.sh's hint dump already uses ioreg for the same
    /// reason. VID/PID are formatted as the 4-digit lowercase hex the bundle's
    /// Info.plist wants.
    func usbDevices() -> [UsbDevice] {
        let out = run("/usr/sbin/ioreg", ["-a", "-r", "-c", "IOUSBHostDevice"])
        guard out.code == 0, let data = out.stdout.data(using: .utf8),
              let list = try? PropertyListSerialization.propertyList(
                  from: data, options: [], format: nil) as? [[String: Any]] else { return [] }
        func hex4(_ any: Any?) -> String? {
            // idVendor/idProduct come as NSNumber; tolerate a string too.
            if let n = any as? Int { return String(format: "0x%04x", n & 0xFFFF) }
            if let s = any as? String, let n = Int(s) { return String(format: "0x%04x", n & 0xFFFF) }
            return nil
        }
        var devices: [UsbDevice] = []
        var seen = Set<String>()
        for it in list {
            guard let vid = hex4(it["idVendor"]), let pid = hex4(it["idProduct"]) else { continue }
            let name = (it["USB Product Name"] as? String)
                ?? (it["IORegistryEntryName"] as? String) ?? L("USB device")
            let man = (it["USB Vendor Name"] as? String) ?? ""
            let label = (man.isEmpty || name.contains(man)) ? name : "\(name) (\(man))"
            // De-dupe identical VID/PID (e.g. two of the same stick) by key.
            let key = "\(vid):\(pid):\(label)"
            if seen.insert(key).inserted { devices.append(UsbDevice(vid: vid, pid: pid, label: label)) }
        }
        return devices
    }

    enum TriggerChoice {
        case cancel // abort the install
        case keepDefault // install, leave the bundle's baked-in trigger
        case device(vid: String, pid: String) // install, rebind to this device
    }

    /// Show a native popup of attached USB devices to use as the smart-card load
    /// trigger (macOS loads the IFD driver only on a USB hotplug whose VID/PID
    /// match the bundle). Returns the user's choice; "Keep default" leaves the
    /// trigger unchanged, a device rebinds it via IFD_VID/IFD_PID.
    func pickUsbTrigger() -> TriggerChoice {
        let devices = usbDevices()
        let a = NSAlert()
        a.messageText = L("Choose the USB trigger device")
        a.informativeText = L("macOS loads the smart-card driver only while a USB device with a matching ID is connected. Choose a device you can leave connected, such as a USB stick, or keep the default trigger.")
        a.addButton(withTitle: L("Install"))
        a.addButton(withTitle: L("Cancel"))
        let popup = NSPopUpButton(frame: NSRect(x: 0, y: 0, width: 340, height: 26))
        popup.addItem(withTitle: L("Keep Default Trigger"))
        for d in devices { popup.addItem(withTitle: "\(d.label)  —  \(d.vid):\(d.pid)") }
        a.accessoryView = popup
        a.window.initialFirstResponder = popup
        NSApp.activate(ignoringOtherApps: true)
        guard a.runModal() == .alertFirstButtonReturn else { return .cancel }
        let idx = popup.indexOfSelectedItem
        if idx <= 0 { return .keepDefault }
        let d = devices[idx - 1]
        return .device(vid: d.vid, pid: d.pid)
    }

    /// One-time privileged install of the smart-card IFD handler (the toggle only
    /// flips the server flag; the handler still has to be copied into the system
    /// drivers dir). Lets the user pick the USB trigger device from a popup
    /// (matching the CLI's select-usb-trigger.sh), passes it to the embedded
    /// installer as IFD_VID/IFD_PID, then runs it (it prompts for admin via its
    /// own GUI dialog).
    @objc func installSmartcardHandler() {
        func say(_ msg: String, _ info: String) {
            let a = NSAlert()
            a.messageText = msg
            a.informativeText = info
            a.addButton(withTitle: L("OK"))
            NSApp.activate(ignoringOtherApps: true)
            _ = a.runModal()
        }
        guard let app = locateServerApp() else {
            say(L("Can't find macrdp.app"), L("Install macrdp.app first, then run this again."))
            return
        }
        let installer = app.appendingPathComponent("Contents/Resources/install-ifd-handler.sh").path
        guard FileManager.default.fileExists(atPath: installer) else {
            say(L("Installer not found"),
                L("This macrdp.app build doesn't bundle the smart-card handler installer."))
            return
        }
        var env: [String: String] = [:]
        var picked: String?
        switch pickUsbTrigger() {
        case .cancel: return
        case .keepDefault: break
        case let .device(vid, pid):
            env["IFD_VID"] = vid
            env["IFD_PID"] = pid
            picked = "\(vid):\(pid)"
        }
        let out = run("/bin/bash", [installer], env: env)
        if out.code == 0 {
            let trigger = picked.map { L("the chosen trigger device (%@)", $0) } ?? L("the USB trigger device")
            say(L("Smart-card handler installed"),
                L("Unplug and reconnect %@ so macOS loads the driver. Make sure the client redirects its smart card.", trigger))
        } else {
            say(L("Install failed"),
                installerError(out))
        }
    }

    /// Preserve the raw diagnostic below a localized summary.
    private func installerError(_ result: (code: Int32, stdout: String)) -> String {
        let summary = L("The installer exited with code %@.", String(result.code))
        let detail = result.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        return detail.isEmpty ? summary : summary + "\n\n" + String(detail.suffix(800))
    }

    // MARK: - Smart-card handler version

    static let ifdInstalledPath = "/usr/local/libexec/SmartCardServices/drivers/ifd-macrdp.bundle"

    enum SmartcardHandlerStatus { case notInstalled, installed, updateRequired }

    /// How a handler bundle reaches macrdp (its MacrdpBridgeProtocol key; a
    /// bundle without it predates the key and is 1), or nil if it isn't there.
    private func ifdBridgeProtocol(at path: String) -> Int? {
        guard FileManager.default.fileExists(atPath: path) else { return nil }
        let plist = URL(fileURLWithPath: path).appendingPathComponent("Contents/Info.plist")
        return (NSDictionary(contentsOf: plist)?["MacrdpBridgeProtocol"] as? Int) ?? 1
    }

    /// Whether the handler is installed, and whether it speaks an older bridge
    /// protocol than the one macrdp.app bundles. A protocol-1 handler can't reach
    /// macrdp at all; a protocol-2 one does, but sends a reset as a power-on, so
    /// the client's card keeps a verified PIN.
    func smartcardHandlerStatus() -> SmartcardHandlerStatus {
        guard let installed = ifdBridgeProtocol(at: Self.ifdInstalledPath) else { return .notInstalled }
        let bundled = locateServerApp()
            .flatMap { ifdBridgeProtocol(at: $0.appendingPathComponent("Contents/Resources/ifd-macrdp.bundle").path) }
        if let bundled, bundled > installed { return .updateRequired }
        return .installed
    }

    /// At launch: if smart-card redirection is on but the installed handler is
    /// too old to reach this macrdp, say so once and offer to update it.
    func offerSmartcardHandlerUpdateIfNeeded() {
        guard parseConfigBool(readConfig()["ENABLE_SMARTCARD_REDIRECTION"] ?? "") == true,
              smartcardHandlerStatus() == .updateRequired else { return }
        let a = NSAlert()
        a.messageText = L("Update the smart-card handler")
        a.informativeText = L("This version of macrdp comes with an updated smart-card driver. Update the driver to keep using redirected cards. macOS will ask for administrator approval once.")
        a.addButton(withTitle: L("Update…"))
        a.addButton(withTitle: L("Later"))
        NSApp.activate(ignoringOtherApps: true)
        if a.runModal() == .alertFirstButtonReturn {
            installSmartcardHandler()
        }
    }

    // MARK: - macrdp Microphone (Core Audio driver)

    static let micDriverInstalledPath = "/Library/Audio/Plug-Ins/HAL/macrdp-mic.driver"

    enum MicDriverStatus { case notInstalled, installed, updateAvailable }

    /// The build number (CFBundleVersion — epoch seconds, monotonic) of a
    /// `.driver` bundle, or nil if it isn't there.
    private func micDriverBuild(at path: String) -> Int? {
        let plist = URL(fileURLWithPath: path).appendingPathComponent("Contents/Info.plist")
        guard let info = NSDictionary(contentsOf: plist),
              let build = info["CFBundleVersion"] as? String else { return nil }
        return Int(build)
    }

    private func bundledMicDriverPath() -> String? {
        locateServerApp()?.appendingPathComponent("Contents/Resources/macrdp-mic.driver").path
    }

    /// Whether the driver is installed, and whether macrdp.app bundles a newer one.
    func micDriverStatus() -> MicDriverStatus {
        guard let installed = micDriverBuild(at: Self.micDriverInstalledPath) else { return .notInstalled }
        if let bundled = bundledMicDriverPath().flatMap(micDriverBuild(at:)), bundled > installed {
            return .updateAvailable
        }
        return .installed
    }

    /// Install (or update) the "macrdp Microphone" driver from the copy macrdp.app
    /// bundles, via its embedded installer — one admin prompt, then Core Audio
    /// restarts so the device appears.
    @objc func installMicDriver() {
        runMicInstaller(args: [], done: L("“macrdp Microphone” is installed"),
                        info: L("Enable microphone redirection and click Apply. In mstsc, select Local Resources → Remote audio → Settings → Record from this computer. In FreeRDP, use /microphone."))
    }

    /// The driver's plug-in object in Core Audio, or nil when it isn't loaded.
    private func micPlugInObject() -> AudioObjectID? {
        var bundleID = "com.clintcan.macrdp.mic" as CFString
        var plugIn = AudioObjectID(kAudioObjectUnknown)
        var size = UInt32(MemoryLayout<AudioObjectID>.size)
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyTranslateBundleIDToPlugIn,
            mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        let status = withUnsafeMutablePointer(to: &bundleID) { qualifier in
            AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address,
                                       UInt32(MemoryLayout<CFString>.size), qualifier, &size, &plugIn)
        }
        return status == noErr && plugIn != kAudioObjectUnknown ? plugIn : nil
    }

    /// The driver's "show only during a session" setting (#374), selector 'mrOS'.
    private static var micSessionOnlyAddress = AudioObjectPropertyAddress(
        mSelector: 0x6D72_4F53, // 'mrOS'
        mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)

    /// Whether "macrdp Microphone" is listed only during a session. The driver
    /// keeps this setting itself, so it applies at once. nil when the driver isn't
    /// loaded or predates the setting.
    func micSessionOnly() -> Bool? {
        guard let plugIn = micPlugInObject(),
              AudioObjectHasProperty(plugIn, &Self.micSessionOnlyAddress) else { return nil }
        var value: Unmanaged<CFPropertyList>?
        var size = UInt32(MemoryLayout<Unmanaged<CFPropertyList>?>.size)
        guard AudioObjectGetPropertyData(plugIn, &Self.micSessionOnlyAddress, 0, nil, &size, &value) == noErr,
              let on = value?.takeRetainedValue() as? Bool else { return nil }
        return on
    }

    /// Change the setting; returns false if the driver refused it.
    @discardableResult
    func setMicSessionOnly(_ on: Bool) -> Bool {
        guard let plugIn = micPlugInObject() else { return false }
        // Core Audio takes a pointer to the variable holding the reference.
        let value: CFPropertyList = on as CFBoolean
        let status = withUnsafePointer(to: value) { pointer in
            AudioObjectSetPropertyData(plugIn, &Self.micSessionOnlyAddress, 0, nil,
                                       UInt32(MemoryLayout<CFPropertyList>.size), pointer)
        }
        if status != noErr {
            NSLog("macrdp: the microphone driver refused the session-only setting (\(status))")
        }
        return status == noErr
    }

    /// Remove the driver — one admin prompt; Core Audio restarts.
    @objc func removeMicDriver() {
        runMicInstaller(args: ["--uninstall"], done: L("“macrdp Microphone” is removed"),
                        info: L("It no longer appears as an input device."))
    }

    private func runMicInstaller(args: [String], done: String, info: String) {
        func say(_ msg: String, _ info: String) {
            let a = NSAlert()
            a.messageText = msg
            a.informativeText = info
            a.addButton(withTitle: L("OK"))
            NSApp.activate(ignoringOtherApps: true)
            _ = a.runModal()
        }
        guard let app = locateServerApp() else {
            say(L("Can't find macrdp.app"), L("Install macrdp.app first, then run this again."))
            return
        }
        let installer = app.appendingPathComponent("Contents/Resources/install-audio-plugin.sh").path
        guard FileManager.default.fileExists(atPath: installer) else {
            say(L("Installer not found"),
                L("This macrdp.app build doesn't bundle the macrdp Microphone driver."))
            return
        }
        let out = run("/bin/bash", [installer] + args)
        if out.code == 0 {
            say(done, info)
        } else {
            say(L("Operation failed"),
                installerError(out))
        }
    }

    // Standard 16:9 virtual-display resolutions, highest 1440p; default 1920×1080.
    static let resolutions: [(Int, Int, String)] = [
        (1280, 720, "1280 × 720"),
        (1600, 900, "1600 × 900"),
        (1920, 1080, "1920 × 1080 (1080p)"),
        (2560, 1440, "2560 × 1440 (1440p)"),
    ]

    /// (bundle id, menu label) curated shortcuts for the Ctrl→Cmd exclude list —
    /// common editors with an embedded terminal that can't be auto-detected.
    /// Anything else is added via "Add an app…" (which reads the bundle id off the
    /// chosen .app, so no need to know it).
    static let remapExcludeApps: [(String, String)] = [
        ("com.microsoft.VSCode", "Visual Studio Code"),
        ("com.microsoft.VSCodeInsiders", "VS Code — Insiders"),
        ("com.todesktop.230313mzl4w4u92", "Cursor"),
    ]

    /// (config value, menu label) for the keyboard-layout picker. The empty
    /// value = no translation (positional keycodes / US ANSI). Values match the
    /// short names `--keyboard-layout` accepts.
    static var keyboardLayouts: [(String, String)] {
        [
            ("", L("US / default (no translation)")),
            ("british", L("British")),
            ("french", L("French (AZERTY)")),
            ("german", L("German (QWERTZ)")),
            ("swissgerman", L("Swiss German")),
            ("spanish", L("Spanish")),
            ("italian", L("Italian")),
            ("portuguese", L("Portuguese")),
            ("brazilian", L("Portuguese (Brazil)")),
            ("dutch", L("Dutch")),
            ("belgian", L("Belgian")),
            ("swedish", L("Swedish")),
            ("norwegian", L("Norwegian")),
            ("danish", L("Danish")),
            ("finnish", L("Finnish")),
            ("russian", L("Russian")),
            ("polish", L("Polish")),
            ("czech", L("Czech")),
            ("hungarian", L("Hungarian")),
        ]
    }

    /// Include loopback clients and use the actual listener, even if config.env
    /// was edited after launch. Defer on an inconclusive process inspection.
    func hasActiveDesktop(pid: Int) -> Bool {
        let result = run("/usr/sbin/lsof", ["-nP", "-a", "-p", String(pid), "-iTCP", "-Fn"])
        return result.code != 0 || Self.hasInboundConnection(result.stdout)
    }

    static func hasInboundConnection(_ listing: String) -> Bool {
        let endpoints = listing.split(separator: "\n").filter { $0.hasPrefix("n") }.map { $0.dropFirst() }
        let ports = Set(endpoints.filter { !$0.contains("->") }.compactMap { $0.split(separator: ":").last })
        guard !ports.isEmpty else { return true }
        return endpoints.contains {
            guard let arrow = $0.range(of: "->"), let port = $0[..<arrow.lowerBound].split(separator: ":").last else { return false }
            return ports.contains(port)
        }
    }

    /// Re-exec the agent so config.env changes take effect, if it's running.
    func applyIfRunning() {
        if agentState().pid != nil {
            _ = run("/bin/launchctl", ["kickstart", "-k", service])
        }
    }

    @objc func editConfig() { ensureConfigExists(); NSWorkspace.shared.open(configURL) }
    @objc func openLogs() {
        if !FileManager.default.fileExists(atPath: logURL.path) {
            FileManager.default.createFile(atPath: logURL.path, contents: Data())
        }
        NSWorkspace.shared.open(logURL)
    }
    @objc func quit() { NSApp.terminate(nil) }

    // MARK: - config.env IO

    func readConfig() -> [String: String] {
        guard let text = try? String(contentsOf: configURL, encoding: .utf8) else { return [:] }
        return parseConfigText(text)
    }

    func ensureConfigExists() {
        let fm = FileManager.default
        try? fm.createDirectory(at: configURL.deletingLastPathComponent(),
                                withIntermediateDirectories: true)
        if !fm.fileExists(atPath: configURL.path) {
            let defaults = """
            BIND="127.0.0.1:3390"
            USE_KEYCHAIN=1
            ENABLE_H264=1
            ENABLE_AAC=0
            HIDPI=0
            UNMINIMIZE=0
            APP_SWITCHER_HUD=0
            ALT_TAB_SWITCH=0
            ENABLE_DRIVE_REDIRECTION=0
            ENABLE_SMARTCARD_REDIRECTION=0
            VIRTUAL_DISPLAY=0
            PRIMARY_MODE=none
            VD_WIDTH=1920
            VD_HEIGHT=1080
            EXTRA_FLAGS=""

            """
            try? defaults.write(to: configURL, atomically: true, encoding: .utf8)
        }
    }

    // MARK: - Process helper

    func run(_ path: String, _ args: [String], env: [String: String]? = nil)
        -> (code: Int32, stdout: String) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = args
        if let env = env, !env.isEmpty {
            var merged = ProcessInfo.processInfo.environment
            for (k, v) in env { merged[k] = v }
            p.environment = merged
        }
        let pipe = Pipe()
        // No caller feeds a child input; never let one wait on ours.
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = pipe
        p.standardError = pipe
        do { try p.run() } catch { return (-1, "") }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return (p.terminationStatus, String(data: data, encoding: .utf8) ?? "")
    }
}

// Headless entry for scripted/MDM deploy + testing (no GUI, no status bar).
let cliArgs = CommandLine.arguments
if cliArgs.contains("--install-agent") || cliArgs.contains("--print-paths") {
    exit(AppController().runHeadless(cliArgs))
}
// Render fixed, non-user samples. Never open the guide or start a server.
if let i = cliArgs.firstIndex(of: "--render-setup"), i + 1 < cliArgs.count {
    NSApplication.shared.setActivationPolicy(.prohibited)
    exit(ScreenshotRenderer.setup(dir: cliArgs[i + 1], controller: AppController()))
}
// The user manual's screenshots (docs/user-manual.md), drawn offscreen.
if let i = cliArgs.firstIndex(of: "--render-screenshots"), i + 1 < cliArgs.count {
    NSApplication.shared.setActivationPolicy(.prohibited)
    exit(ScreenshotRenderer.run(dir: cliArgs[i + 1], controller: AppController()))
}

let app = NSApplication.shared
let controller = AppController()
app.delegate = controller
app.run()
