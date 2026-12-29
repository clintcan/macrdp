import XCTest
@testable import macrdptray

final class DiagnosticsTests: XCTestCase {
    private let mask = DiagnosticsMask(
        account: "clint",
        home: "/Users/clint",
        hostNames: ["Clints-Mac-mini.local", "Clints-Mac-mini", "Clint’s Mac mini"]
    )

    private func redact(_ text: String, masked: Bool = true) -> String {
        redactDiagnostics(text, mask: masked ? mask : nil, addresses: AddressPlaceholders())
    }

    func testPasswordsGoEvenUnmasked() {
        for line in [
            "EXTRA_FLAGS=\"--password hunter2 --fps 30\"",
            "EXTRA_FLAGS=--password=hunter2",
            "args: --password 'two words' --verbose",
        ] {
            let out = redact(line, masked: false)
            XCTAssertFalse(out.contains("hunter2"), out)
            XCTAssertFalse(out.contains("two words"), out)
            XCTAssertTrue(out.contains("--password"), out)
            XCTAssertTrue(out.contains("<removed>"), out)
        }
        XCTAssertTrue(redact("EXTRA_FLAGS=\"--password hunter2 --fps 30\"", masked: false).contains("--fps 30"))
    }

    func testUnmaskedKeepsAddressesAndNames() {
        let line = "event=\"accept\" src_ip=192.168.0.185 host=\"Clints-Mac-mini.local\" user=clint"
        XCTAssertEqual(redact(line, masked: false), line)
    }

    func testAddressesKeepTheirKindAndStayConsistent() {
        let places = AddressPlaceholders()
        let a = redactDiagnostics("src_ip=192.168.0.185 then 8.8.8.8 and 100.101.2.3",
                                  mask: mask, addresses: places)
        let b = redactDiagnostics("again src_ip=192.168.0.185", mask: mask, addresses: places)
        XCTAssertEqual(a, "src_ip=ip-1 (LAN) then ip-2 (public) and ip-3 (CGNAT or Tailscale)")
        XCTAssertEqual(b, "again src_ip=ip-1 (LAN)", "the same address keeps its placeholder")
    }

    func testWhatIdentifiesNobodyStays() {
        let line = "listening addr=0.0.0.0:3390, loopback 127.0.0.1, mstsc 10.0.26100.9949, at 10:14:09.123, v0.19.6"
        XCTAssertEqual(redact(line), line)
    }

    func testNamesAndHomeAreReplaced() {
        let line = "user=clint host=\"Clints-Mac-mini.local\" path=/Users/clint/Library/Logs client_name=MacBook-Pro computer Clint’s Mac mini"
        let out = redact(line)
        XCTAssertEqual(out, "user=<user> host=\"<this-mac>\" path=~/Library/Logs client_name=<client> computer <this-mac>")
    }

    func testCameraNamesAreReplaced() {
        XCTAssertEqual(
            redact("camera device_name=Ciphone Camera virtual_channel=RDCamera_Device_0\nnext device_name=\"Clint’s iPhone Camera\"\nlast device_name=MacBook Pro Camera"),
            "camera device_name=<device> virtual_channel=RDCamera_Device_0\nnext device_name=<device>\nlast device_name=<device>"
        )
        XCTAssertTrue(redact("device_name=X", masked: false).contains("device_name=X"))
    }

    func testAccountNameNotInsideAWord() {
        XCTAssertEqual(redact("clinton clint_x clint-b clint mclint"), "clinton <user>_x <user>-b <user> mclint")
        XCTAssertEqual(redact("/private/tmp/-Users-clint-Documents/x"), "/private/tmp/-Users-<user>-Documents/x")
    }

    func testIPv6OnlyWhereAnAddressIsExpected() {
        let out = redact("peer=fe80::1c2:3ff:fe44:5566 sock [2001:db8::7]:3390 loop [::1]:3390 time 10:14:09")
        XCTAssertEqual(out, "peer=ip-2 (IPv6) sock [ip-1 (IPv6)]:3390 loop [::1]:3390 time 10:14:09")
    }

    func testTailStartsAtALine() throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("diag-\(UUID().uuidString).log")
        defer { try? FileManager.default.removeItem(at: url) }
        try "first line\nsecond line\nthird\n".write(to: url, atomically: true, encoding: .utf8)
        XCTAssertEqual(tailOfFile(url, limit: 1000), "first line\nsecond line\nthird\n")
        XCTAssertEqual(tailOfFile(url, limit: 10), "third\n")
        XCTAssertNil(tailOfFile(url.appendingPathExtension("missing"), limit: 10))
    }
}
