import Foundation

// Storing the account password in the Keychain without putting it in a
// process's arguments (GHSA-w8w5-9q5x-4v5p).
//
// It used to be stored with `security add-generic-password … -w <password>`.
// `/bin/ps` is setuid root on macOS, so every account on the Mac can read
// another user's process arguments, and the login password was readable while
// the command ran. `security -i` reads the same command from stdin instead.
// The tool stays `/usr/bin/security`: the item's access list trusts it, which
// is what lets the server (started by launchd, with no one to answer a prompt)
// read the password with no Keychain prompt.

/// One argument for a `security -i` command line: double-quoted, with `\` and
/// `"` escaped (its parser treats both specially inside quotes).
func securityQuote(_ s: String) -> String {
    "\"" + s.replacingOccurrences(of: "\\", with: "\\\\")
        .replacingOccurrences(of: "\"", with: "\\\"") + "\""
}

/// The `security -i` input that stores `password` for `service`/`account`
/// (updating an existing item) in `keychain` (nil: the default, the login
/// keychain), or nil when a value holds a line break or NUL, which would end
/// the command early. A macOS login password can't contain one.
func securityAddPasswordCommand(
    service: String, account: String, password: String, keychain: String? = nil
) -> String? {
    for value in [service, account, password, keychain ?? ""]
    where value.unicodeScalars.contains(where: { $0 == "\n" || $0 == "\r" || $0 == "\0" }) {
        return nil
    }
    let target = keychain.map { " " + securityQuote($0) } ?? ""
    return "add-generic-password -U -s \(securityQuote(service)) -a \(securityQuote(account))"
        + " -w \(securityQuote(password))\(target)\n"
}

/// Whether `output` of `security find-generic-password -w` is `password`.
/// `security` prints a password with a byte outside printable ASCII as hex.
func keychainOutputMatches(_ output: String, password: String) -> Bool {
    let value = output.hasSuffix("\n") ? String(output.dropLast()) : output
    if value == password { return true }
    let hex = password.utf8.map { String(format: "%02x", $0) }.joined()
    return value.lowercased() == hex
}

/// Stores `password` for `account` under `service` through `security -i`, then
/// reads it back: `security -i` exits 0 even when the command inside fails.
func storeKeychainPassword(
    service: String, account: String, password: String, keychain: String? = nil
) -> Bool {
    guard let command = securityAddPasswordCommand(
        service: service, account: account, password: password, keychain: keychain
    ) else { return false }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/bin/security")
    p.arguments = ["-i"]
    let input = Pipe()
    p.standardInput = input
    p.standardOutput = FileHandle.nullDevice
    p.standardError = FileHandle.nullDevice
    do { try p.run() } catch { return false }
    input.fileHandleForWriting.write(Data(command.utf8))
    try? input.fileHandleForWriting.close()
    p.waitUntilExit()

    let check = Process()
    check.executableURL = URL(fileURLWithPath: "/usr/bin/security")
    check.arguments = ["find-generic-password", "-s", service, "-a", account, "-w"]
        + (keychain.map { [$0] } ?? [])
    let out = Pipe()
    check.standardInput = FileHandle.nullDevice
    check.standardOutput = out
    check.standardError = FileHandle.nullDevice
    do { try check.run() } catch { return false }
    let data = out.fileHandleForReading.readDataToEndOfFile()
    check.waitUntilExit()
    guard check.terminationStatus == 0, let text = String(data: data, encoding: .utf8) else {
        return false
    }
    return keychainOutputMatches(text, password: password)
}
