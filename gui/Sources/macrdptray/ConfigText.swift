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
    for raw in text.split(whereSeparator: \.isNewline) {
        var line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if line.isEmpty || line.hasPrefix("#") { continue }
        if line.hasPrefix("export ") { line = String(line.dropFirst("export ".count)) }
        guard let eq = line.firstIndex(of: "=") else { continue }
        let key = String(line[..<eq]).trimmingCharacters(in: .whitespaces)
        let value = configTextValue(String(line[line.index(after: eq)...]).trimmingCharacters(in: .whitespaces))
        d[key] = value
    }
    return d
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
