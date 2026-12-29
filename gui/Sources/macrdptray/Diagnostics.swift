import AppKit
import Foundation
import UniformTypeIdentifiers

/// What to hide from a diagnostics file besides passwords, which always go.
struct DiagnosticsMask {
    /// The Mac account name (`NSUserName()`).
    let account: String
    /// The home folder, shown as `~`.
    let home: String
    /// This Mac's names: its host name, with and without `.local`, and its
    /// computer name.
    let hostNames: [String]
}

/// Placeholders for IP addresses, the same one for the same address in every
/// file of one export.
final class AddressPlaceholders {
    private var known: [String: String] = [:]

    func placeholder(for address: String, kind: String) -> String {
        if let p = known[address] { return p }
        let p = "ip-\(known.count + 1) (\(kind))"
        known[address] = p
        return p
    }
}

/// What kind of address an IPv4 address is, kept when it is masked: whether a
/// client came over the local network, a VPN or the internet matters when
/// reading a log. `nil` for one that identifies nobody (loopback, any).
func ipv4Kind(_ octets: [Int]) -> String? {
    switch (octets[0], octets[1]) {
    case (127, _), (0, _): return nil
    case (10, _), (192, 168), (172, 16...31): return "LAN"
    case (100, 64...127): return "CGNAT or Tailscale"
    case (169, 254): return "link-local"
    default: return "public"
    }
}

private func replacing(
    _ text: String, _ pattern: String, options: NSRegularExpression.Options = [],
    _ transform: (NSTextCheckingResult, NSString) -> String?
) -> String {
    guard let re = try? NSRegularExpression(pattern: pattern, options: options) else { return text }
    let ns = text as NSString
    var out = ""
    var last = 0
    for m in re.matches(in: text, range: NSRange(location: 0, length: ns.length)) {
        guard let new = transform(m, ns) else { continue }
        out += ns.substring(with: NSRange(location: last, length: m.range.location - last))
        out += new
        last = m.range.location + m.range.length
    }
    out += ns.substring(from: last)
    return out
}

/// A diagnostics text with passwords removed and, with a `mask`, the
/// addresses and names that identify the user, this Mac or a client replaced.
func redactDiagnostics(_ text: String, mask: DiagnosticsMask?, addresses: AddressPlaceholders) -> String {
    // A password on a command line (EXTRA_FLAGS, a plist's arguments), always.
    var s = replacing(text, #"(--password)(=|\s+)("[^"]*"|'[^']*'|\S+)"#) { m, ns in
        ns.substring(with: m.range(at: 1)) + ns.substring(with: m.range(at: 2)) + "<removed>"
    }
    guard let mask else { return s }

    if !mask.home.isEmpty { s = s.replacingOccurrences(of: mask.home, with: "~") }
    for name in mask.hostNames.filter({ !$0.isEmpty }).sorted(by: { $0.count > $1.count }) {
        s = s.replacingOccurrences(of: name, with: "<this-mac>", options: .caseInsensitive)
    }
    if !mask.account.isEmpty {
        let word = NSRegularExpression.escapedPattern(for: mask.account)
        // Not inside a longer word, but next to a dash, dot or underscore too:
        // a name inside a path like -Users-name- or a host like name-mbp.
        s = replacing(s, #"(?<![A-Za-z0-9])"# + word + #"(?![A-Za-z0-9])"#) { _, _ in "<user>" }
    }
    // A client's computer name, as the server logs it.
    s = replacing(s, #"(client_name[=:]\s*"?)([^\s",]+)"#) { m, ns in
        ns.substring(with: m.range(at: 1)) + "<client>"
    }
    // A camera's name, which often carries its owner's (an iPhone's): the
    // value runs to the next `key=`, or the end of the line.
    s = replacing(s, #"(device_name=)("[^"\n]*"|[^\n]*?)(?=\s+[A-Za-z_]+=|\n|$)"#,
                  options: [.anchorsMatchLines]) { m, ns in
        ns.substring(with: m.range(at: 1)) + "<device>"
    }
    // IPv4 addresses anywhere.
    s = replacing(s, #"(?<![0-9.])(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?![0-9]|\.[0-9])"#) { m, ns in
        let octets = (1...4).compactMap { Int(ns.substring(with: m.range(at: $0))) }
        guard octets.count == 4, octets.allSatisfy({ $0 <= 255 }) else { return nil }
        guard let kind = ipv4Kind(octets) else { return nil }
        return addresses.placeholder(for: ns.substring(with: m.range), kind: kind)
    }
    // IPv6 only where an address is expected (brackets, address fields), so
    // times like 10:14:09 stay as they are.
    s = replacing(s, #"\[([0-9A-Fa-f]*:[0-9A-Fa-f:.]*)\]"#) { m, ns in
        let a = ns.substring(with: m.range(at: 1))
        return a == "::1" || a == "::" ? nil : "[" + addresses.placeholder(for: a, kind: "IPv6") + "]"
    }
    s = replacing(s, #"((?:src_ip|addr|peer|ip)=\"?)([0-9A-Fa-f]*:[0-9A-Fa-f]*:[0-9A-Fa-f:.]*)"#) { m, ns in
        let a = ns.substring(with: m.range(at: 2))
        guard a != "::1", a != "::" else { return nil }
        return ns.substring(with: m.range(at: 1)) + addresses.placeholder(for: a, kind: "IPv6")
    }
    return s
}

/// The last `limit` bytes of a file, from the start of a line, or `nil` if it
/// can't be read.
func tailOfFile(_ url: URL, limit: Int) -> String? {
    guard let handle = try? FileHandle(forReadingFrom: url) else { return nil }
    defer { try? handle.close() }
    let size = (try? handle.seekToEnd()) ?? 0
    let start = size > UInt64(limit) ? size - UInt64(limit) : 0
    try? handle.seek(toOffset: start)
    guard let data = try? handle.readToEnd() else { return "" }
    var text = String(decoding: data, as: UTF8.self)
    if start > 0, let newline = text.firstIndex(of: "\n") {
        text = String(text[text.index(after: newline)...])
    }
    return text
}

extension AppController {
    /// Ask where to save a diagnostics zip, write it off the main thread, and
    /// show it in Finder.
    @objc func exportDiagnostics() {
        let stamp = { () -> String in
            let f = DateFormatter()
            f.dateFormat = "yyyyMMdd-HHmm"
            return f.string(from: Date())
        }()
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "macrdp-diagnostics-\(stamp).zip"
        panel.allowedContentTypes = [.zip]
        panel.message = L("A zip of macrdp's logs, settings and versions, to attach to a bug report. Passwords are never included.")
        let hide = NSButton(checkboxWithTitle: L("Hide addresses and names"), target: nil, action: nil)
        hide.state = .on
        let box = NSView(frame: NSRect(x: 0, y: 0, width: 360, height: 36))
        hide.frame = NSRect(x: 16, y: 8, width: 330, height: 20)
        box.addSubview(hide)
        panel.accessoryView = box
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK, let dest = panel.url else { return }
        let masked = hide.state == .on
        DispatchQueue.global(qos: .userInitiated).async {
            let ok = self.writeDiagnostics(to: dest, masked: masked)
            DispatchQueue.main.async {
                if ok {
                    NSWorkspace.shared.activateFileViewerSelecting([dest])
                } else {
                    let alert = NSAlert()
                    alert.messageText = L("The diagnostics file couldn't be created.")
                    alert.runModal()
                }
            }
        }
    }

    /// The zip's contents, in a temporary folder zipped with ditto.
    func writeDiagnostics(to dest: URL, masked: Bool) -> Bool {
        let fm = FileManager.default
        let work = fm.temporaryDirectory.appendingPathComponent("macrdp-diag-\(UUID().uuidString)")
        let folder = work.appendingPathComponent(dest.deletingPathExtension().lastPathComponent)
        defer { try? fm.removeItem(at: work) }
        guard (try? fm.createDirectory(at: folder.appendingPathComponent("logs"),
                                       withIntermediateDirectories: true)) != nil else { return false }

        let host = ProcessInfo.processInfo.hostName
        let mask = masked ? DiagnosticsMask(
            account: NSUserName(),
            home: home.path,
            hostNames: [host, host.replacingOccurrences(of: ".local", with: ""),
                        Host.current().localizedName ?? ""]
        ) : nil
        let addresses = AddressPlaceholders()
        func put(_ name: String, _ text: String) {
            let clean = redactDiagnostics(text, mask: mask, addresses: addresses)
            try? clean.write(to: folder.appendingPathComponent(name), atomically: true, encoding: .utf8)
        }

        var versions = "controller: \(Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "?")"
        versions += " (\(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "?"))\n"
        if let app = locateServerApp() {
            let out = run(app.appendingPathComponent("Contents/MacOS/macrdp").path, ["--version"]).stdout
            versions += "server: \(out.trimmingCharacters(in: .whitespacesAndNewlines)) at \(app.path)\n"
        } else {
            versions += "server: not found\n"
        }
        versions += "macOS: \(ProcessInfo.processInfo.operatingSystemVersionString)\n"
        versions += "model: \(run("/usr/sbin/sysctl", ["-n", "hw.model"]).stdout)"
        versions += "architecture: \(run("/usr/bin/uname", ["-m"]).stdout)"
        put("versions.txt", versions)

        if let config = try? String(contentsOf: configURL, encoding: .utf8) { put("config.env", config) }
        put("launchagent.txt", run("/bin/launchctl", ["print", service]).stdout)
        let support = home.appendingPathComponent("Library/Application Support/macrdp")
        for name in ["permission-status.json", "auth-status"] {
            if let text = try? String(contentsOf: support.appendingPathComponent(name), encoding: .utf8) {
                put(name, text)
            }
        }
        let logs = home.appendingPathComponent("Library/Logs")
        let tails: [(String, Int)] = [
            ("macrdp.log", 10_000_000), ("macrdp.log.1", 10_000_000),
            ("macrdp.err.log", 2_000_000), ("macrdp-audit.log", 2_000_000),
        ]
        for (name, limit) in tails {
            if let text = tailOfFile(logs.appendingPathComponent(name), limit: limit) {
                put("logs/\(name)", text)
            }
        }

        let readme = """
        macrdp diagnostics, made \(Date()) by the controller.

        versions.txt: the controller, the server, macOS and the Mac model.
        config.env: the settings (any --password value is removed).
        launchagent.txt: how launchd runs the server (state, last exit code).
        permission-status.json, auth-status: what the server last reported.
        logs/: the server's recent logs: the end of the current and previous log (10 MB each),
        and of the error and audit logs (2 MB each).

        Addresses and names hidden: \(masked ? "yes. IP addresses are numbered placeholders that keep their kind (LAN, public…); host, client, camera and account names and the home folder are replaced" : "no")
        Passwords are never included.
        """
        try? readme.write(to: folder.appendingPathComponent("README.txt"), atomically: true, encoding: .utf8)

        try? fm.removeItem(at: dest)
        return run("/usr/bin/ditto", ["-c", "-k", "--keepParent", folder.path, dest.path]).code == 0
    }
}
