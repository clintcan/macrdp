import Foundation

// config.env is one KEY=value per line, and the server turns each line into
// flags. A value is ours to write but can come from outside the controller
// (an app's bundle id, a pasted path), so nothing may carry a line break into
// the file: one would add a line of the writer's choosing.

/// `value` with every control character (CR, LF, NUL, tab, ...) removed, so it
/// stays on its own `KEY=value` line.
func configSafeValue(_ value: String) -> String {
    String(String.UnicodeScalarView(value.unicodeScalars.filter {
        !CharacterSet.controlCharacters.contains($0)
    }))
}

/// Whether `id` is a bundle identifier as Apple defines CFBundleIdentifier:
/// non-empty, only ASCII letters, digits, `.` and `-`. The exclude list is
/// comma-separated in config.env, so anything else is refused, not cleaned.
func isValidBundleIdentifier(_ id: String) -> Bool {
    !id.isEmpty && id.unicodeScalars.allSatisfy {
        ("a"..."z").contains($0) || ("A"..."Z").contains($0)
            || ("0"..."9").contains($0) || $0 == "." || $0 == "-"
    }
}
