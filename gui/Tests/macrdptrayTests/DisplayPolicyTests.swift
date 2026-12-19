import XCTest
@testable import macrdptray

final class DisplayPolicyTests: XCTestCase {
    func testMenuMatchesOnlyTheRunningAgentAndPrefersItsNewestOffer() throws {
        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? fm.removeItem(at: dir) }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let entries = ["park-123-a.sock", "park-12-b.sock.tmp", "park-12-c.sock", "park-12-d.sock"]
            .map { dir.appendingPathComponent($0) }
        for (index, entry) in entries.enumerated() {
            try Data().write(to: entry)
            try fm.setAttributes([.modificationDate: Date(timeIntervalSince1970: Double(index + 1))],
                                 ofItemAtPath: entry.path)
        }
        XCTAssertNil(AppController.displayOffer(pid: 1, entries: entries))
        XCTAssertEqual(AppController.displayOffer(pid: 123, entries: entries), entries[0])
        XCTAssertEqual(AppController.displayOffer(pid: 12, entries: entries), entries[3])
        XCTAssertNil(AppController.displayOffer(pid: 12, entries: Array(entries.prefix(2))))
    }
}
