import Darwin
import Foundation

/// The LaunchAgent reports its own grants. Checking TCC in the controller
/// would check a different executable and could prompt for the wrong app.
struct PermissionSnapshot: Codable, Equatable {
    let pid: Int
    let screen: Bool
    let accessibility: Bool
    let checkedAt: Int
    let requestID: String
    let restartNeeded: Bool
    // Older servers only provided the aggregate restart flag.
    var screenRestartNeeded: Bool? = nil
    var accessibilityRestartNeeded: Bool? = nil
    var freshCheckFailed: Bool? = nil
    var idleApply: Bool? = nil
    var restartDeferred: Bool? = nil
    var captureRetryPending: Bool? = nil
    // New servers report accessibility=false when AX trust alone is
    // insufficient to post global events. Older reports omit the detail.
    var inputRestricted: Bool? = nil

    func pendingRestart(_ action: PermissionAction) -> Bool {
        switch action {
        case .check, .apply: return restartNeeded
        case .screen: return screen && (screenRestartNeeded ?? restartNeeded)
        case .accessibility: return accessibility && (accessibilityRestartNeeded ?? restartNeeded)
        }
    }
}

/// The server action and the privacy pane identifier still refer to
/// Accessibility on all three generations. Resolve titles at display time
/// so changing the controller language also updates an open guide.
enum PermissionLayout {
    case classic, deviceControl, protectionOverride

    init(_ version: OperatingSystemVersion) {
        switch (version.majorVersion, version.minorVersion) {
        case (..<27, _): self = .classic
        case (27, ..<3): self = .deviceControl
        default: self = .protectionOverride
        }
    }

    static let current = Self(ProcessInfo.processInfo.operatingSystemVersion)
    var supportsDrag: Bool { self != .protectionOverride }

    var inputTitle: String {
        switch self {
        case .classic: return L("Accessibility")
        case .deviceControl: return L("Device Control and Data Access")
        case .protectionOverride: return L("System & App Protection Override")
        }
    }

    var screenTitle: String {
        self == .classic ? L("Screen Recording") : L("Screen & System Audio Recording")
    }

    var addHint: String {
        supportsDrag
            ? L("Open each pane below. Drag this icon into its list or use + to add macrdp.app, then turn on the switch.")
            : L("In Privacy & Security, select macrdp.app for both permissions. Click + if it’s missing. The controller needs no access.")
    }

    func showsSteps(for action: PermissionAction, report: PermissionSnapshot?) -> Bool {
        self == .protectionOverride && action == .accessibility &&
            (report?.accessibility != true || report?.freshCheckFailed == true || report?.inputRestricted == nil)
    }
}

enum PermissionAction: String, Codable {
    case check, screen, accessibility, apply

    var privacyURL: URL? {
        let pane: String
        switch self {
        case .check, .apply: return nil
        case .screen: pane = "Privacy_ScreenCapture"
        case .accessibility: pane = "Privacy_Accessibility"
        }
        return URL(string: "x-apple.systempreferences:com.apple.preference.security?" + pane)
    }

    // Pane URLs are best effort. Keep the manual path visible even when
    // the system accepts a link but opens the wrong page.
    func openPane(using open: (URL) -> Bool) -> Bool {
        guard let url = privacyURL else { return false }
        if open(url) { return true }
        if let privacy = URL(string: "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension") {
            _ = open(privacy)
        }
        return false
    }
}

/// One request file per server. Coalesce rechecks after a trip to System
/// Settings without overwriting an in-flight request or replaying a prompt.
struct PermissionQueue {
    private(set) var id: String?
    private(set) var action: PermissionAction?
    private(set) var queuedCheck = false
    private(set) var queuedInputSetup = false
    var waiting: Bool { id != nil }

    mutating func begin(_ id: String, action: PermissionAction) {
        self.id = id
        self.action = action
    }

    // A click just after opening the guide can race its initial silent
    // check. Never overwrite the inbox or queue a second prompt behind one.
    mutating func deferInputSetupDuringCheck() {
        if action == .check { queuedInputSetup = true }
    }

    mutating func deferCheckIfBusy() -> Bool {
        if waiting { queuedCheck = true }
        return waiting
    }

    /// The caller separately verifies the server PID and process start time.
    mutating func finish(_ id: String) -> Bool {
        guard id == self.id else { return false }
        let check = queuedCheck
        self = PermissionQueue()
        return check
    }
}

/// The LaunchAgent can still be running an older copy after the controller
/// has moved. Never suggest granting access to a different installation.
enum ServerBundle {
    static func running(pid: Int) -> URL? {
        guard pid > 0, let processID = pid_t(exactly: pid) else { return nil }
        var buffer = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        let length = UInt32(buffer.count)
        guard proc_pidpath(processID, &buffer, length) > 0 else { return nil }
        let executable = URL(fileURLWithFileSystemRepresentation: buffer, isDirectory: false, relativeTo: nil)
        return bundle(containing: executable)
    }

    static func bundle(containing executable: URL) -> URL? {
        guard executable.isFileURL,
              executable.pathComponents.suffix(4).elementsEqual(["macrdp.app", "Contents", "MacOS", "macrdp"])
        else { return nil }
        return executable.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }
}

struct PermissionStore {
    let directory: URL

    private struct Request: Encodable {
        let pid: Int
        let requestID: String
        let action: PermissionAction
    }

    private enum Failure: LocalizedError {
        case unavailable
        var errorDescription: String? {
            L("Waiting for the running macrdp server to report its permissions.")
        }
    }

    /// A read is always passive. The caller supplies the current launchctl PID.
    /// Even a matching PID can be recycled after a reboot, so also check that
    /// the server wrote this status during the current process's lifetime.
    func read(pid: Int?) -> PermissionSnapshot? {
        guard let pid, pid > 0, let processID = pid_t(exactly: pid) else { return nil }
        let url = directory.appendingPathComponent("permission-status.json")
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
              attrs[.type] as? FileAttributeType == .typeRegular,
              let size = attrs[.size] as? NSNumber, size.intValue <= 4096,
              let data = try? Data(contentsOf: url),
              let status = try? JSONDecoder().decode(PermissionSnapshot.self, from: data),
              status.pid == pid, status.checkedAt > 0,
              !status.accessibility || status.inputRestricted != true,
              status.requestID.isEmpty || UUID(uuidString: status.requestID) != nil
        else { return nil }

        var info = proc_bsdinfo()
        let length = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(processID, PROC_PIDTBSDINFO, 0, &info, length) == length,
              info.pbi_uid == geteuid(),
              UInt64(status.checkedAt) >= info.pbi_start_tvsec
        else { return nil }
        return status
    }

    /// The caller waits for a snapshot bearing this request ID. Never queue
    /// work for the next launch or a server without permission reporting.
    @discardableResult
    func request(_ action: PermissionAction, pid: Int?) throws -> String {
        guard let current = read(pid: pid) else { throw Failure.unavailable }
        let id = UUID().uuidString.lowercased()
        let request = Request(pid: current.pid, requestID: id, action: action)
        let data = try JSONEncoder().encode(request)
        let url = directory.appendingPathComponent("permission-request.json")
        try data.write(to: url, options: .atomic)
        return id
    }
}

/// One reminder per missing-grant episode. Suppression only controls windows,
/// never permission checks or applying newly granted access.
struct PermissionFlow {
    static let suppressKey = "suppressAutomaticSetupGuide"
    enum Destination { case guide, connection }
    private var attemptedPID: Int?
    private var lastAttempt = Date.distantPast
    private var reminded = false

    static func destination(firstUse: Bool, report: PermissionSnapshot?, suppressed: Bool) -> Destination {
        let missing = report.map { $0.freshCheckFailed != true && (!$0.screen || !$0.accessibility) } ?? false
        return !suppressed && (firstUse || missing) ? .guide : .connection
    }

    mutating func observe(_ report: PermissionSnapshot, suppressed: Bool) -> Bool {
        guard report.freshCheckFailed != true else { return false }
        if report.screen && report.accessibility {
            reminded = false
            return false
        }
        guard !suppressed && !reminded else { return false }
        reminded = true
        return true
    }

    func shouldRestart(_ report: PermissionSnapshot, now: Date) -> Bool {
        report.freshCheckFailed != true && report.screen && report.accessibility &&
            report.idleApply == true && report.captureRetryPending != true && report.restartNeeded &&
            attemptedPID != report.pid && now.timeIntervalSince(lastAttempt) >= 30
    }

    mutating func deferred(pid: Int) {
        if attemptedPID == pid { attemptedPID = nil }
    }

    mutating func attemptedRestart(pid: Int, now: Date) {
        attemptedPID = pid
        lastAttempt = now
    }
}
