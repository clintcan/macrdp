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
}
