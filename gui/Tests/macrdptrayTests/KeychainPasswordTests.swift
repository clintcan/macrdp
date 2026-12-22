import Foundation
import XCTest
@testable import macrdptray

/// GHSA-w8w5-9q5x-4v5p: the password goes to `security -i` on stdin, never in
/// a process's arguments.
final class KeychainPasswordTests: XCTestCase {
    func testTheCommandQuotesEveryValue() {
        XCTAssertEqual(
            securityAddPasswordCommand(service: "macrdp", account: "me", password: #"a"b\c d"#),
            #"add-generic-password -U -s "macrdp" -a "me" -w "a\"b\\c d""# + "\n")
        XCTAssertEqual(
            securityAddPasswordCommand(service: "s", account: "a", password: "p", keychain: "/k db"),
            #"add-generic-password -U -s "s" -a "a" -w "p" "/k db""# + "\n")
    }

    func testALineBreakIsRefusedRatherThanCutShort() {
        for bad in ["a\nb", "a\rb", "a\r\nb", "a\0b"] {
            XCTAssertNil(securityAddPasswordCommand(service: "s", account: "a", password: bad))
        }
        XCTAssertNil(securityAddPasswordCommand(service: "s", account: "a\n", password: "p"))
    }

    func testTheReadBackMatchesPlainAndHexOutput() {
        XCTAssertTrue(keychainOutputMatches("plain\n", password: "plain"))
        // `security -w` prints a password outside printable ASCII as hex.
        XCTAssertTrue(keychainOutputMatches("c3bc\n", password: "ü"))
        XCTAssertTrue(keychainOutputMatches("7461620968\n", password: "tab\th"))
        XCTAssertFalse(keychainOutputMatches("other\n", password: "plain"))
        XCTAssertFalse(keychainOutputMatches("\n", password: "plain"))
    }

    /// The real round trip through `security -i`, on a throwaway keychain
    /// (never the login keychain). Skipped where a keychain can't be created.
    func testPasswordsRoundTripThroughTheKeychain() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("macrdp-kc-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let keychain = dir.appendingPathComponent("test.keychain-db").path
        func security(_ args: [String]) -> Int32 {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: "/usr/bin/security")
            p.arguments = args
            p.standardInput = FileHandle.nullDevice
            p.standardOutput = FileHandle.nullDevice
            p.standardError = FileHandle.nullDevice
            guard (try? p.run()) != nil else { return -1 }
            p.waitUntilExit()
            return p.terminationStatus
        }
        guard security(["create-keychain", "-p", "throwaway", keychain]) == 0 else {
            throw XCTSkip("can't create a keychain here")
        }
        defer { _ = security(["delete-keychain", keychain]) }
        XCTAssertEqual(security(["unlock-keychain", "-p", "throwaway", keychain]), 0)

        let passwords = [
            "simple", "with space", #"dq"inside"#, "sq'inside", #"back\slash"#, #"trail\"#,
            "$HOME `x` !bang", "tab\there", "ümlaut€", "#hash;semi", #"a"b\c'd e"#,
        ]
        for (i, password) in passwords.enumerated() {
            XCTAssertTrue(
                storeKeychainPassword(
                    service: "macrdp-test", account: "acct\(i)", password: password,
                    keychain: keychain),
                password)
        }
        // Updating an existing item (-U) stores the new value.
        XCTAssertTrue(storeKeychainPassword(
            service: "macrdp-test", account: "acct0", password: "changed", keychain: keychain))
        // A failed store is reported (`security -i` itself exits 0).
        XCTAssertFalse(storeKeychainPassword(
            service: "macrdp-test", account: "x", password: "p",
            keychain: dir.appendingPathComponent("missing.keychain-db").path))
    }
}
