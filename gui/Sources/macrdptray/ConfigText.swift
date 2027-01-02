import Foundation

/// Parse `config.env` text the way the server reads it (`src/main.rs`,
/// `ConfigFile::parse` and `config_value`), so the controller shows what the
/// server will do.
///
/// Lines may end in `\n`, `\r\n` or `\r`. Splitting on `"\n"` alone treated a
/// `\r\n` pair as one character and didn't split there, so a key on the line
/// after a Windows line ending was read as part of that line: after a comment
/// line, the key was skipped as a comment. On the Mac mini that hid
/// `ADAPTIVE_BITRATE=1` and `ENABLE_LOSSY_AUDIO=1` (2026-12-19): the Settings
/// window showed both off while the server had them on.
func parseConfigText(_ text: String) -> [String: String] {
    var d: [String: String] = [:]
    for raw in configLines(text) {
        guard let (key, rawValue) = configKeyValue(raw) else { continue }
        d[key] = configTextValue(rawValue)
    }
    return d
}

/// The file's lines, split at `\n`, `\r\n` or `\r` (the same characters the
/// server splits at), without a leading byte-order mark.
func configLines(_ text: String) -> [String] {
    let text = text.hasPrefix("\u{feff}") ? String(text.dropFirst()) : text
    return text.split(omittingEmptySubsequences: false,
                      whereSeparator: { $0 == "\n" || $0 == "\r" || $0 == "\r\n" })
        .map(String.init)
}

/// A setting line's key and raw value; nil for blank and comment lines.
func configKeyValue(_ raw: String) -> (String, String)? {
    var line = raw.trimmingCharacters(in: .whitespaces)
    if line.isEmpty || line.hasPrefix("#") { return nil }
    if line.hasPrefix("export ") { line = String(line.dropFirst("export ".count)) }
    guard let eq = line.firstIndex(of: "=") else { return nil }
    let key = String(line[..<eq]).trimmingCharacters(in: .whitespaces)
    return (key, String(line[line.index(after: eq)...]).trimmingCharacters(in: .whitespaces))
}

/// `text` with `key` set to `value`. A key listed more than once is changed
/// where the server reads it, the last copy; before, the first copy was
/// changed and the setting stayed as it was. A new key goes at the end.
func configTextSetting(_ text: String, key: String, value: String) -> String {
    var lines = configLines(text)
    if let i = lines.lastIndex(where: { configKeyValue($0)?.0 == key }) {
        lines[i] = "\(key)=\(value)"
    } else if let last = lines.last, last.trimmingCharacters(in: .whitespaces).isEmpty {
        lines.insert("\(key)=\(value)", at: lines.count - 1)
    } else {
        lines.append("\(key)=\(value)")
    }
    // Always end with exactly one trailing newline: a config file with no
    // final newline makes a later append run onto the last key (which once
    // corrupted VD_HEIGHT and a new key).
    let body = lines.joined(separator: "\n")
    return body.hasSuffix("\n") ? body : body + "\n"
}

/// An on/off value as the server reads it (`src/config_bool.rs`): true for
/// 1/true/yes/on, false for 0/false/no/off (any case), nil for anything else,
/// which the server treats as not set.
func parseConfigBool(_ value: String) -> Bool? {
    switch value.trimmingCharacters(in: .whitespaces).lowercased() {
    case "1", "true", "yes", "on": return true
    case "0", "false", "no", "off": return false
    default: return nil
    }
}

/// One value: one layer of matching quotes removed, and a `# comment` after
/// whitespace (outside the quotes) dropped, as a shell and the server do.
func configTextValue(_ raw: String) -> String {
    for q in ["\"", "'"] {
        if raw.hasPrefix(q) {
            let rest = raw.dropFirst()
            if let end = rest.firstIndex(of: Character(q)) {
                let after = rest[rest.index(after: end)...].trimmingCharacters(in: .whitespaces)
                if after.isEmpty || after.hasPrefix("#") { return String(rest[..<end]) }
            }
            return raw
        }
    }
    var previousWasSpace = false
    for (offset, c) in raw.enumerated() {
        if c == "#" && previousWasSpace {
            return String(raw.prefix(offset)).trimmingCharacters(in: .whitespaces)
        }
        previousWasSpace = c.isWhitespace
    }
    return raw
}

/// Where the server reads the account password, by the server's rule
/// (`src/main.rs`, the USERNAME / PASSWORD_FILE / USE_KEYCHAIN keys).
/// Flags in EXTRA_FLAGS aren't considered.
enum PasswordSource: Equatable {
    /// The login Keychain, item "macrdp" under this account.
    case keychain(account: String)
    /// A file the user keeps (PASSWORD_FILE); the server re-reads it while
    /// it waits for a valid password.
    case file(path: String)
    /// PASSWORD_FILE with USE_KEYCHAIN=1: the server refuses to start.
    case conflict
    /// Neither (USE_KEYCHAIN=0): a terminal prompt or a flag.
    case other
}

func configPasswordSource(_ cfg: [String: String], user: String) -> PasswordSource {
    let file = cfg["PASSWORD_FILE"].flatMap { $0.isEmpty ? nil : $0 }
    let keychain = parseConfigBool(cfg["USE_KEYCHAIN"] ?? "") ?? (file == nil)
    let account = cfg["USERNAME"].flatMap { $0.isEmpty ? nil : $0 } ?? user
    switch (file, keychain) {
    case (let path?, false): return .file(path: path)
    case (.some, true): return .conflict
    case (nil, true): return .keychain(account: account)
    case (nil, false): return .other
    }
}
