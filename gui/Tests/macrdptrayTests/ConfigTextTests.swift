import XCTest
@testable import macrdptray

final class ConfigTextTests: XCTestCase {
    /// The Mac mini's config (2026-12-19): comment lines ending in \r\n hid the
    /// key on the next line, so the Settings window showed it off.
    func testAKeyAfterAWindowsLineEndingIsRead() {
        let text = "# Congestion-responsive H.264 bitrate\r\n# climbs back when clean.\r\nADAPTIVE_BITRATE=1\n\r\n# Needs ENABLE_AAC=1\r\nENABLE_LOSSY_AUDIO=1\nBIND=0.0.0.0:3390\n"
        let cfg = parseConfigText(text)
        XCTAssertEqual(cfg["ADAPTIVE_BITRATE"], "1")
        XCTAssertEqual(cfg["ENABLE_LOSSY_AUDIO"], "1")
        XCTAssertEqual(cfg["BIND"], "0.0.0.0:3390")
        XCTAssertNil(cfg["ENABLE_AAC"], "a key inside a comment isn't a setting")
    }

    func testLineEndingsOfEveryKind() {
        let cfg = parseConfigText("A=1\r\nB=2\rC=3\nD=4")
        XCTAssertEqual(cfg, ["A": "1", "B": "2", "C": "3", "D": "4"])
    }

    /// Values read as the server reads them (src/main.rs config_value).
    func testValuesMatchTheServer() {
        XCTAssertEqual(configTextValue("1"), "1")
        XCTAssertEqual(configTextValue("1  # was 0"), "1")
        XCTAssertEqual(configTextValue("a#b"), "a#b")
        XCTAssertEqual(configTextValue("\"--fps 24\""), "--fps 24")
        XCTAssertEqual(configTextValue("\"--fps 24\"  # flags"), "--fps 24")
        XCTAssertEqual(configTextValue("'/tmp/a #b'"), "/tmp/a #b")
        XCTAssertEqual(configTextValue("\"unterminated"), "\"unterminated")
        XCTAssertEqual(configTextValue(""), "")
        let cfg = parseConfigText("export KEY=\"v\"\nALT_BACKTICK_SWITCH=1  # TEMP note\n")
        XCTAssertEqual(cfg["KEY"], "v")
        XCTAssertEqual(cfg["ALT_BACKTICK_SWITCH"], "1")
    }

    /// Only \n, \r\n and \r end a line, as on the server; a byte-order mark
    /// is ignored.
    func testLineEndingsMatchTheServer() {
        XCTAssertEqual(parseConfigText("\u{feff}A=1\u{2028}B=2\n"), ["A": "1\u{2028}B=2"])
    }

    func testOnOffValuesMatchTheServer() {
        for v in ["1", "true", "Yes", " ON "] { XCTAssertEqual(parseConfigBool(v), true, v) }
        for v in ["0", "False", "no", "off"] { XCTAssertEqual(parseConfigBool(v), false, v) }
        for v in ["", "2", "enabled"] { XCTAssertNil(parseConfigBool(v), v) }
    }

    /// A duplicated key is changed where the server reads it (the last copy).
    func testWritingChangesTheCopyTheServerReads() {
        let text = "ADAPTIVE_BITRATE=0\nBIND=0.0.0.0:3390\nADAPTIVE_BITRATE=1\n"
        let out = configTextSetting(text, key: "ADAPTIVE_BITRATE", value: "0")
        XCTAssertEqual(parseConfigText(out)["ADAPTIVE_BITRATE"], "0")
        XCTAssertEqual(out, "ADAPTIVE_BITRATE=0\nBIND=0.0.0.0:3390\nADAPTIVE_BITRATE=0\n")
    }

    func testWritingKeepsTheRestOfTheFile() {
        // Windows line endings and an export line are read; comments stay.
        let text = "# note\r\nexport HIDPI=1\r\n# Needs ENABLE_AAC=1\r\nBIND=127.0.0.1:3390"
        let out = configTextSetting(text, key: "HIDPI", value: "0")
        XCTAssertEqual(out, "# note\nHIDPI=0\n# Needs ENABLE_AAC=1\nBIND=127.0.0.1:3390\n")
        // A new key goes at the end, without a blank line before it.
        XCTAssertEqual(configTextSetting("A=1\n", key: "B", value: "2"), "A=1\nB=2\n")
        XCTAssertEqual(configTextSetting("", key: "B", value: "2"), "B=2\n")
    }

    /// The Settings window shows what the server does.
    func testSettingsShowWhatTheServerDoes() {
        let controller = AppController()
        func model(_ cfg: [String: String]) -> SettingsModel {
            SettingsModel(controller: controller, sample: cfg)
        }
        XCTAssertTrue(model(["ENABLE_H264": "true"]).bool("ENABLE_H264"))
        XCTAssertFalse(model(["ENABLE_H264": "off"]).bool("ENABLE_H264", default: true))
        XCTAssertTrue(model(["ENABLE_H264": "2"]).bool("ENABLE_H264", default: true))

        XCTAssertEqual(model(["PRIMARY_MODE": "Shield"]).primaryMode, "shield")
        XCTAssertEqual(model(["PRIMARY_MODE": "none", "CAPTURE_PRIMARY": "1"]).primaryMode, "capture")
        XCTAssertEqual(model(["PRIMARY_MODE": "", "CAPTURE_PRIMARY": "yes"]).primaryMode, "capture")
        XCTAssertEqual(model(["PRIMARY_MODE": "shield", "CAPTURE_PRIMARY": "1"]).primaryMode, "shield")
        XCTAssertEqual(model(["PRIMARY_MODE": "sheild", "CAPTURE_PRIMARY": "1"]).primaryMode, "none")

        XCTAssertTrue(model(["BIND": "[::]:3390"]).allowNetwork)
        XCTAssertTrue(model(["BIND": "192.168.1.20:3390"]).allowNetwork)
        XCTAssertFalse(model(["BIND": "127.0.0.1:3390"]).allowNetwork)
        XCTAssertFalse(model(["BIND": "[::1]:3390"]).allowNetwork)
        XCTAssertFalse(model([:]).allowNetwork)

        XCTAssertEqual(model(["EXTRA_FLAGS": "--fps 24 --bitrate=10"]).bitrateMbps, "10")
        XCTAssertEqual(model(["EXTRA_FLAGS": "--bitrate\t9"]).bitrateMbps, "9")
        let m = model(["EXTRA_FLAGS": "--fps 24 --bitrate=10"])
        m.setBitrate("8")
        XCTAssertEqual(m.draft["EXTRA_FLAGS"], "--fps 24")
        XCTAssertEqual(m.bitrateMbps, "8")
    }

    /// The server's rule (src/main.rs): PASSWORD_FILE replaces the Keychain,
    /// USE_KEYCHAIN then defaults off, both on is a startup error, and the
    /// Keychain item is under USERNAME (else this user).
    func testPasswordSourceMatchesTheServer() {
        func src(_ cfg: [String: String]) -> PasswordSource { configPasswordSource(cfg, user: "me") }
        XCTAssertEqual(src([:]), .keychain(account: "me"))
        XCTAssertEqual(src(["USERNAME": "alice"]), .keychain(account: "alice"))
        XCTAssertEqual(src(["USERNAME": ""]), .keychain(account: "me"))
        XCTAssertEqual(src(["USE_KEYCHAIN": "maybe"]), .keychain(account: "me"))
        XCTAssertEqual(src(["PASSWORD_FILE": "/p/pw"]), .file(path: "/p/pw"))
        XCTAssertEqual(src(["PASSWORD_FILE": "/p/pw", "USE_KEYCHAIN": "no"]), .file(path: "/p/pw"))
        XCTAssertEqual(src(["PASSWORD_FILE": "/p/pw", "USE_KEYCHAIN": "1"]), .conflict)
        XCTAssertEqual(src(["PASSWORD_FILE": "", "USE_KEYCHAIN": "1"]), .keychain(account: "me"))
        XCTAssertEqual(src(["USE_KEYCHAIN": "0"]), .other)
        // As read from a file, quotes and a trailing comment removed.
        XCTAssertEqual(src(parseConfigText("PASSWORD_FILE=\"/p/pw\"  # mine\n")), .file(path: "/p/pw"))
    }

    /// The manual's screenshots come from a sample: they don't show what's
    /// installed on the Mac that renders them.
    func testScreenshotSampleShowsNothingInstalled() {
        let sample = SettingsModel(controller: AppController(), sample: [:])
        XCTAssertEqual(sample.micDriverStatus, .notInstalled)
        XCTAssertEqual(sample.smartcardHandlerStatus, .notInstalled)
        // Sharp text is on unless LOSSLESS_TEXT turns it off, as on the server.
        XCTAssertTrue(sample.bool("LOSSLESS_TEXT", default: true))
        XCTAssertFalse(SettingsModel(controller: AppController(), sample: ["LOSSLESS_TEXT": "0"])
            .bool("LOSSLESS_TEXT", default: true))
    }
}
