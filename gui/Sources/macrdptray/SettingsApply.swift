import Foundation

enum ApplyState: Equatable {
    case idle, saving, saveFailed, restarting, stopped, restarted, restartFailed, unconfirmed

    var busy: Bool { self == .saving || self == .restarting }
}

/// Run off the main thread. launchd may hold kickstart for the rest of
/// its ten-second minimum runtime even on a healthy server.
struct SettingsApply {
    let url: URL
    let pid: () -> Int?
    let restart: () -> Bool
    let listening: (Int, UInt16) -> Bool

    init(controller: AppController) {
        url = controller.configURL
        pid = { controller.agentState().pid }
        restart = {
            controller.run("/bin/launchctl", ["kickstart", "-k", controller.service]).code == 0
        }
        listening = { pid, port in
            controller.run("/usr/sbin/lsof", ["-nP", "-a", "-p", String(pid),
                                              "-iTCP:\(port)", "-sTCP:LISTEN", "-Fp"]).code == 0
        }
    }

    init(url: URL, pid: @escaping () -> Int?, restart: @escaping () -> Bool,
         listening: @escaping (Int, UInt16) -> Bool) {
        self.url = url
        self.pid = pid
        self.restart = restart
        self.listening = listening
    }

    func save(_ changes: [String: String]) throws -> [String: String] {
        // Start from disk so unrelated edits made since opening Settings survive.
        var text = try String(contentsOf: url, encoding: .utf8)
        for (key, value) in changes.sorted(by: { $0.key < $1.key }) {
            text = configTextSetting(text, key: key, value: configSafeValue(value))
        }
        try text.write(to: url, atomically: true, encoding: .utf8)
        return parseConfigText(text)
    }

    func activate(_ config: [String: String], timeout: TimeInterval = 10) -> ApplyState {
        guard let old = pid() else { return .stopped }
        guard restart() else { return .restartFailed }
        let bind = config["BIND"] ?? "127.0.0.1:3390"
        guard let part = bind.split(separator: ":").last, let port = UInt16(part) else {
            return .unconfirmed
        }
        // Allow startup time *after* kickstart returns. A PID alone may
        // belong to an instance waiting for a password, without a listener.
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        repeat {
            if let new = pid(), new != old, listening(new, port), pid() == new {
                return .restarted
            }
            if ProcessInfo.processInfo.systemUptime >= deadline { return .unconfirmed }
            Thread.sleep(forTimeInterval: 0.25)
        } while true
    }
}
