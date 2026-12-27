import AppKit
import SwiftUI

// Draft model backing the tabbed Settings window (SettingsWindow.swift).
//
// Everything the old menu toggled lands in config.env as KEY=value, applied by
// re-exec'ing the LaunchAgent (`launchctl kickstart -k`). The menu wrote + kick-
// started on EVERY click (one server restart per toggle). This model instead
// loads config.env into an in-memory `draft`, lets the UI mutate the draft with
// NO disk write and NO restart, and applies everything at once on Apply (write
// the changed keys, then a single kickstart). Revert reloads from disk.
//
// Imperative actions (password, smart-card installer, camera extension, log/pane
// opens) are NOT part of the draft — they run immediately via the controller,
// exactly as before. Only declarative config lives in the draft.
final class SettingsModel: ObservableObject {
    unowned let controller: AppController

    /// Config exactly as last read from disk (all keys, GUI-managed or not).
    /// The draft compares against this verbatim; legacy-key back-compat (e.g.
    /// CAPTURE_PRIMARY) is handled by computed accessors, not by rewriting it.
    @Published private(set) var saved: [String: String]
    /// Working copy the UI edits; differs from `saved` exactly when dirty.
    @Published var draft: [String: String]
    @Published private(set) var applyState: ApplyState = .idle
    /// Cached at open + after Apply (NOT recomputed in the view body — it shells
    /// out to `launchctl`, which per-render would spawn a subprocess per keystroke).
    @Published private(set) var serverRunning = false
    /// Which section the sidebar shows. Hoisted here (not local @State) so the
    /// main-menu "Section" items can navigate the window too.
    @Published var section: SettingsSection = .status

    /// A model over `sample` instead of the on-disk config, for
    /// `--render-screenshots`: reads and writes nothing.
    init(controller: AppController, sample: [String: String]) {
        self.controller = controller
        self.saved = sample
        self.draft = sample
        self.isSample = true
    }

    /// Drawn from a sample (`--render-screenshots`): what's installed on this
    /// Mac isn't shown, so the manual's images don't depend on the Mac they
    /// were made on.
    private(set) var isSample = false

    var smartcardHandlerStatus: AppController.SmartcardHandlerStatus {
        isSample ? .notInstalled : controller.smartcardHandlerStatus()
    }

    var micDriverStatus: AppController.MicDriverStatus {
        isSample ? .notInstalled : controller.micDriverStatus()
    }

    init(controller: AppController) {
        self.controller = controller
        controller.ensureConfigExists()
        let cfg = controller.readConfig()
        self.saved = cfg
        self.draft = cfg
        self.serverRunning = controller.agentState().pid != nil
    }

    /// True when the draft diverges from the on-disk config, i.e. Apply has work.
    var isDirty: Bool { draft != saved }

    func revert() {
        guard applyState != .saving else { return }
        draft = saved
        if applyState == .saveFailed { applyState = .idle }
    }

    func apply() {
        guard !isSample else { return }
        apply(using: SettingsApply(controller: controller))
    }

    func apply(using operation: SettingsApply) {
        guard !applyState.busy, isDirty, controller.pendingSettings == nil else { return }
        let snapshot = draft
        let changes = snapshot.filter { saved[$0.key] != $0.value }
        controller.pendingSettings = self
        applyState = .saving
        DispatchQueue.global(qos: .userInitiated).async { [self] in
            let config: [String: String]
            do {
                config = try operation.save(changes)
            } catch {
                DispatchQueue.main.async { [self] in
                    controller.pendingSettings = nil
                    applyState = .saveFailed
                }
                return
            }
            DispatchQueue.main.async { [self] in
                // Keep edits made after the user pressed Apply.
                let newer = draft.filter { snapshot[$0.key] != $0.value }
                saved = config
                draft = config.merging(newer) { _, latest in latest }
                applyState = .restarting
            }
            let result = operation.activate(config)
            DispatchQueue.main.async { [self] in
                controller.pendingSettings = nil
                serverRunning = result == .restarted
                applyState = result
            }
        }
    }

    // MARK: - Typed value access + SwiftUI bindings

    /// As the server reads it: 1/true/yes/on or 0/false/no/off; absent, empty
    /// or anything else is the default.
    func bool(_ key: String, default def: Bool = false) -> Bool {
        parseConfigBool(draft[key] ?? "") ?? def
    }

    func string(_ key: String, default def: String = "") -> String { draft[key] ?? def }

    func setBool(_ key: String, _ value: Bool) {
        // Video migration requires H.264. Clear it before normalize() can
        // turn H.264 back on, leaving the UDP tunnel available for audio.
        if key == "ENABLE_H264", !value, bool("UDP_MIGRATE_EGFX") {
            draft["UDP_MIGRATE_EGFX"] = "0"
        }
        draft[key] = value ? "1" : "0"
        normalize()
    }

    func setString(_ key: String, _ value: String) {
        draft[key] = value
        normalize()
    }

    func boolBinding(_ key: String, default def: Bool = false) -> Binding<Bool> {
        Binding(get: { self.bool(key, default: def) }, set: { self.setBool(key, $0) })
    }

    func stringBinding(_ key: String, default def: String = "") -> Binding<String> {
        Binding(get: { self.string(key, default: def) }, set: { self.setString(key, $0) })
    }

    // MARK: - Dependent-key constraints (mirror the old menu auto-enable logic)

    // Turning a PARENT off is always authoritative — it resets its dependent
    // child, never the reverse (a child requirement must not re-enable a parent
    // the user just switched off). Enabling a mode forces its parent on in the
    // setter that owns that intent (setPrimaryMode), not here. Each branch mutates
    // only when the value would actually change, so an unrelated toggle never
    // appends spurious keys, and a legacy CAPTURE_PRIMARY=1 config is left intact
    // until the user touches the display settings.
    private func normalize() {
        let mode = draft["PRIMARY_MODE"] ?? ""
        let modeActive = mode != "" && mode != "none"
        // Virtual display off => no primary-screen takeover (reset the mode +
        // retire the legacy capture flag). No "force VD on" branch: setPrimaryMode
        // already enables VD when a mode is chosen, so this can't fight a VD-off.
        if !bool("VIRTUAL_DISPLAY") {
            if modeActive { draft["PRIMARY_MODE"] = "none" }
            if bool("RESTORE_WINDOWS_ON_DISCONNECT") {
                draft["RESTORE_WINDOWS_ON_DISCONNECT"] = "0"
            }
            if bool("CAPTURE_PRIMARY") { draft["CAPTURE_PRIMARY"] = "0" }
        }
        // No headless mode => clear the lock/unlock pair. Both only run inside the
        // headless session watcher, so without a mode the server ignores them
        // (with a startup warning) and a stale ON would silently re-arm the moment
        // a mode is picked again. `primaryMode` honors a legacy CAPTURE_PRIMARY=1.
        // The main-display switch is for plain virtual-display mode: the
        // headless modes do it themselves, and the server refuses both.
        if !bool("VIRTUAL_DISPLAY") || primaryMode != "none" {
            if bool("MAIN_DISPLAY_WHILE_CONNECTED") {
                draft["MAIN_DISPLAY_WHILE_CONNECTED"] = "0"
            }
        }
        if primaryMode == "none" {
            if bool("LOCK_ON_DISCONNECT") { draft["LOCK_ON_DISCONNECT"] = "0" }
            if bool("AUTO_UNLOCK") { draft["AUTO_UNLOCK"] = "0" }
        }
        if !disconnectLockEnabled && bool("RELEASE_DISPLAY_AFTER_LOCK") {
            draft["RELEASE_DISPLAY_AFTER_LOCK"] = "0"
        }
        // Multi-monitor only where the server accepts it: it refuses to start
        // with --multi-monitor and no virtual display, a headless mode, or
        // --no-client-resolution (in EXTRA_FLAGS).
        if bool("MULTI_MONITOR") && !multiMonitorAllowed {
            draft["MULTI_MONITOR"] = "0"
        }
        // Tunnel off => clear the video-migrate child. Tunnel on + migrate on =>
        // ensure H.264 (the migrate toggle is UI-disabled until the tunnel is on,
        // so this never has to re-enable the tunnel itself).
        if !bool("ENABLE_UDP_MULTITRANSPORT") {
            if bool("UDP_MIGRATE_EGFX") { draft["UDP_MIGRATE_EGFX"] = "0" }
        } else if bool("UDP_MIGRATE_EGFX") {
            draft["ENABLE_H264"] = "1"
        }
    }

    // Implied settings are computed, so switching back restores the user's
    // choice without writing a forced value into the config file.
    var windowMoveRequired: Bool {
        bool("VIRTUAL_DISPLAY") && primaryMode == "detach"
    }

    var moveWindows: Bool {
        bool("VIRTUAL_DISPLAY") && (windowMoveRequired || bool("RESTORE_WINDOWS_ON_DISCONNECT"))
    }

    var moveWindowsBinding: Binding<Bool> {
        Binding(get: { self.moveWindows }, set: { value in
            guard self.bool("VIRTUAL_DISPLAY"), !self.windowMoveRequired else { return }
            self.setBool("RESTORE_WINDOWS_ON_DISCONNECT", value)
        })
    }

    // MARK: - Multi-monitor

    /// Whether `MULTI_MONITOR` can be on: the server needs the virtual display
    /// and refuses it with a headless mode or `--no-client-resolution`. (A HiDPI
    /// virtual display is fine: multi-monitor sessions run at 1x.)
    var multiMonitorAllowed: Bool {
        let extra = draft["EXTRA_FLAGS"] ?? ""
        return bool("VIRTUAL_DISPLAY")
            && primaryMode == "none"
            && !extra.contains("--no-client-resolution")
    }

    // MARK: - Network bind (loopback <-> all interfaces, port preserved)

    var bindDisplay: String { string("BIND", default: "127.0.0.1:3390") }

    /// On for any address other than loopback: `[::]:3390` or a LAN address
    /// accepts connections from the network just as `0.0.0.0` does.
    var allowNetwork: Bool { !Self.isLoopbackBind(bindDisplay) }

    static func isLoopbackBind(_ bind: String) -> Bool {
        var host = bind.trimmingCharacters(in: .whitespaces)
        if host.hasPrefix("["), let end = host.firstIndex(of: "]") {
            host = String(host[host.index(after: host.startIndex)..<end])
        } else if let colon = host.lastIndex(of: ":") {
            host = String(host[..<colon])
        }
        return host.hasPrefix("127.") || host == "::1" || host.lowercased() == "localhost"
    }

    func setAllowNetwork(_ on: Bool) {
        let port = bindDisplay.split(separator: ":").last.map(String.init) ?? "3390"
        setString("BIND", "\(on ? "0.0.0.0" : "127.0.0.1"):\(port)")
    }

    // MARK: - Primary-screen mode

    /// Effective mode, honoring a legacy `CAPTURE_PRIMARY=1` config that predates
    /// `PRIMARY_MODE` (so the picker reflects reality without rewriting the file).
    var primaryMode: String {
        // The server's rule (src/main.rs): case and spaces ignored, an unknown
        // mode is none, and the old CAPTURE_PRIMARY applies when the mode is
        // none, empty or absent.
        let m = (draft["PRIMARY_MODE"] ?? "").trimmingCharacters(in: .whitespaces).lowercased()
        if ["detach", "capture", "shield"].contains(m) { return m }
        if !m.isEmpty && m != "none" { return "none" }
        return bool("CAPTURE_PRIMARY") ? "capture" : "none"
    }

    /// Choosing a mode makes `PRIMARY_MODE` authoritative and retires the legacy
    /// `CAPTURE_PRIMARY` boolean, so the server never sees a conflicting pair.
    func setPrimaryMode(_ mode: String) {
        draft["PRIMARY_MODE"] = mode
        if mode != "none" { draft["VIRTUAL_DISPLAY"] = "1" }
        if bool("CAPTURE_PRIMARY") { draft["CAPTURE_PRIMARY"] = "0" }
        normalize()
    }

    var disconnectLockEnabled: Bool {
        bool("VIRTUAL_DISPLAY") && primaryMode != "none" && bool("LOCK_ON_DISCONNECT")
    }

    var releaseAfterLock: Bool {
        disconnectLockEnabled && bool("RELEASE_DISPLAY_AFTER_LOCK")
    }

    var releaseAfterLockBinding: Binding<Bool> {
        Binding(get: { self.releaseAfterLock }, set: { value in
            guard self.disconnectLockEnabled else { return }
            self.setBool("RELEASE_DISPLAY_AFTER_LOCK", value)
        })
    }

    // MARK: - Virtual-display resolution

    var resolution: String {
        "\(string("VD_WIDTH", default: "1920"))x\(string("VD_HEIGHT", default: "1080"))"
    }
    func setResolution(_ wxh: String) {
        let parts = wxh.split(separator: "x")
        guard parts.count == 2 else { return }
        draft["VD_WIDTH"] = String(parts[0])
        draft["VD_HEIGHT"] = String(parts[1])
        normalize()
    }

    // MARK: - H.264 bitrate ceiling (Mbit/s)

    /// Effective ceiling: the BITRATE key if set, else a `--bitrate N` left in
    /// EXTRA_FLAGS (back-compat with hand-edited configs), else the default (6).
    var bitrateMbps: String {
        if let b = draft["BITRATE"], !b.isEmpty { return b }
        if let n = Self.extraFlagsFlag(string("EXTRA_FLAGS"), flag: "--bitrate") { return n }
        return "6"
    }

    /// Set the ceiling via BITRATE and strip any `--bitrate N` from EXTRA_FLAGS so
    /// the two can never disagree (the server would otherwise take the last one).
    func setBitrate(_ mbps: String) {
        draft["BITRATE"] = mbps
        let extra = string("EXTRA_FLAGS")
        let cleaned = Self.stripFlag(extra, flag: "--bitrate")
        if cleaned != extra { draft["EXTRA_FLAGS"] = cleaned }
        normalize()
    }

    // MARK: - Cursor pointer scale (CURSOR_SCALE)

    /// Presets shown in the cursor-scale Picker.
    static var cursorScalePresets: [(String, String)] {
        [
            ("1.0", L("1.0× (native size)")),
            ("1.25", "1.25×"),
            ("1.5", "1.5×"),
            ("1.75", "1.75×"),
            ("2.0", "2.0×"),
            ("2.5", "2.5×"),
            ("3.0", "3.0×"),
        ]
    }

    /// Effective cursor scale: CURSOR_SCALE if set, else `--cursor-scale N` in
    /// EXTRA_FLAGS, else "1.0". Normalizes whole numbers like "1"/"2" to "1.0"/"2.0".
    var cursorScale: String {
        let raw: String
        if let s = draft["CURSOR_SCALE"]?.trimmingCharacters(in: .whitespaces), !s.isEmpty {
            raw = s
        } else if let s = Self.extraFlagsFlag(string("EXTRA_FLAGS"), flag: "--cursor-scale") {
            raw = s
        } else {
            return "1.0"
        }
        if let d = Double(raw) {
            for (tag, _) in Self.cursorScalePresets {
                if let td = Double(tag), abs(d - td) < 0.001 { return tag }
            }
        }
        return raw
    }

    func setCursorScale(_ value: String) {
        draft["CURSOR_SCALE"] = value
        let extra = string("EXTRA_FLAGS")
        let cleaned = Self.stripFlag(extra, flag: "--cursor-scale")
        if cleaned != extra { draft["EXTRA_FLAGS"] = cleaned }
        normalize()
    }

    /// EXTRA_FLAGS tokens, split at any whitespace as the server splits them.
    private static func extraFlagsTokens(_ extra: String) -> [String] {
        extra.split(whereSeparator: \.isWhitespace).map(String.init)
    }

    /// The value of the last `flag N` or `flag=N` in EXTRA_FLAGS (the server
    /// takes the last one).
    private static func extraFlagsFlag(_ extra: String, flag: String) -> String? {
        let toks = extraFlagsTokens(extra)
        let prefix = "\(flag)="
        var found: String?
        for (i, tok) in toks.enumerated() {
            if tok == flag, i + 1 < toks.count { found = toks[i + 1] }
            if tok.hasPrefix(prefix) { found = String(tok.dropFirst(prefix.count)) }
        }
        return found
    }

    private static func stripFlag(_ extra: String, flag: String) -> String {
        let toks = extraFlagsTokens(extra)
        let prefix = "\(flag)="
        var out: [String] = []
        var i = 0
        while i < toks.count {
            if toks[i] == flag {
                i += 2
                continue
            }
            if toks[i].hasPrefix(prefix) {
                i += 1
                continue
            }
            out.append(toks[i])
            i += 1
        }
        return out.joined(separator: " ")
    }

    // MARK: - Ctrl->Cmd exclude list (NO_REMAP_APPS)

    func excludeList() -> [String] {
        string("NO_REMAP_APPS")
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    func setExcludeList(_ apps: [String]) {
        var seen = Set<String>()
        let deduped = apps.filter { !$0.isEmpty && seen.insert($0).inserted }
        setString("NO_REMAP_APPS", deduped.joined(separator: ","))
    }

    func isExcluded(_ bundle: String) -> Bool { excludeList().contains(bundle) }

    func toggleExclude(_ bundle: String, _ on: Bool) {
        var list = excludeList()
        if on {
            if !list.contains(bundle) { list.append(bundle) }
        } else {
            list.removeAll { $0 == bundle }
        }
        setExcludeList(list)
    }

    /// Pick any .app and add its bundle id to the exclude list (draft-only; the
    /// change applies with the next Apply). Reads the id off the bundle so the
    /// user never types it.
    func addExcludeApp() {
        let panel = NSOpenPanel()
        panel.title = L("Choose an App to Keep Ctrl Unmapped In")
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = [.application]
        panel.directoryURL = URL(fileURLWithPath: "/Applications")
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK, let url = panel.url,
              let bundle = Bundle(url: url)?.bundleIdentifier else { return }
        // The id is the app's own claim; refuse one that isn't a plain bundle
        // id rather than write it into config.env (see ConfigSafety.swift).
        guard isValidBundleIdentifier(bundle) else {
            NSSound.beep()
            return
        }
        var list = excludeList()
        list.append(bundle)
        setExcludeList(list)
    }

    // MARK: - Remote-desktop preset (draft-only)

    /// Stage the recommended "remote into my Mac" config in the draft (headless
    /// virtual display + detach the physical panel + H.264 + app-switcher HUD).
    /// The user reviews and hits Apply; unlike the old menu preset it does not
    /// self-install/start — Start on the tray does that.
    func applyRemoteDesktopPreset() {
        draft["VIRTUAL_DISPLAY"] = "1"
        draft["PRIMARY_MODE"] = "detach"
        draft["ENABLE_H264"] = "1"
        draft["APP_SWITCHER_HUD"] = "1"
        if (draft["VD_WIDTH"] ?? "").isEmpty { draft["VD_WIDTH"] = "1920" }
        if (draft["VD_HEIGHT"] ?? "").isEmpty { draft["VD_HEIGHT"] = "1080" }
        normalize()
    }
}
