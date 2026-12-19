import Darwin
import XCTest
@testable import macrdptray

final class DisplayPolicyTests: XCTestCase {
    private let pid = Int(getpid())

    // Keep the socket path within Darwin's sun_path even with a long TMPDIR.
    private func withDirectory(_ body: (URL) throws -> Void) throws {
        let fm = FileManager.default
        let dir = URL(fileURLWithPath: "/tmp/tray-\(UUID().uuidString)")
        try fm.createDirectory(at: dir, withIntermediateDirectories: false,
                               attributes: [.posixPermissions: 0o700])
        defer { try? fm.removeItem(at: dir) }
        try body(dir)
    }

    private func withListener(_ url: URL, _ body: (Int32) throws -> Void) throws {
        let listener = socket(AF_UNIX, SOCK_STREAM, 0)
        guard listener >= 0 else { return XCTFail("socket failed") }
        defer { Darwin.close(listener) }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        let bytes = url.path.utf8CString
        guard bytes.count <= MemoryLayout.size(ofValue: address.sun_path) else {
            return XCTFail("fixture path is too long")
        }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: bytes.map { UInt8(bitPattern: $0) }) }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bound == 0, fcntl(listener, F_SETFL, O_NONBLOCK) == 0, listen(listener, 4) == 0 else {
            return XCTFail("fixture setup failed: \(errno)")
        }
        try body(listener)
    }

    // Bound every server operation independently of the client's deadline.
    private func inputReady(_ fd: Int32) -> Bool {
        var event = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
        return Darwin.poll(&event, 1, 1500) > 0
    }

    private func withConnection(_ listener: Int32, _ body: (Int32) -> Void) {
        guard inputReady(listener) else { return XCTFail("no client connection") }
        let peer = Darwin.accept(listener, nil, nil)
        guard peer >= 0 else { return XCTFail("accept failed") }
        defer { Darwin.close(peer) }
        // Probe connections have already closed before accept. Read EOF
        // directly without configuring write options on a closed peer.
        guard fcntl(peer, F_SETFL, O_NONBLOCK) == 0 else {
            return XCTFail("nonblocking accept failed: \(errno)")
        }
        body(peer)
    }

    func testOldServerAndStaleOrMismatchedOffersStayHidden() throws {
        try withDirectory { dir in
            let url = dir.appendingPathComponent("park-\(pid)-a.sock")
            XCTAssertNil(AppController.displayOffer(pid: pid, entries: []))
            try Data().write(to: url)
            XCTAssertNil(AppController.displayOffer(pid: pid, entries: [url]))
            try FileManager.default.removeItem(at: url)
            try withListener(url) { listener in
                XCTAssertNil(AppController.displayOffer(pid: pid + 1, entries: [url]))
                XCTAssertFalse(AppController.requestDisplayRelease(url.path, pid: pid + 1))
                withConnection(listener) { peer in
                    var byte: UInt8 = 0
                    XCTAssertEqual(Darwin.read(peer, &byte, 1), 0, "PID mismatch sent a request")
                }
            }
            XCTAssertNil(AppController.displayOffer(pid: pid, entries: [url]))
            XCTAssertFalse(AppController.requestDisplayRelease(url.path, pid: pid))
        }
    }

    func testMenuUsesNewestLiveOfferAndProbesWithoutReleasing() throws {
        try withDirectory { dir in
            let old = dir.appendingPathComponent("park-\(pid)-a.sock")
            let new = dir.appendingPathComponent("park-\(pid)-b.sock")
            try withListener(old) { _ in
                try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1)],
                                                      ofItemAtPath: old.path)
                try withListener(new) { listener in
                    XCTAssertEqual(AppController.displayOffer(pid: pid, entries: [old, new]), new)
                    withConnection(listener) { peer in
                        var byte: UInt8 = 0
                        XCTAssertEqual(Darwin.read(peer, &byte, 1), 0, "a probe must send no payload")
                    }
                }
                XCTAssertFalse(AppController.requestDisplayRelease(new.path, pid: pid))
                XCTAssertEqual(AppController.displayOffer(pid: pid, entries: [old, new]), old)
            }
        }
    }

    private enum Reply { case byte(UInt8), eof, silence }

    private func exchange(_ reply: Reply, expected: Bool) throws {
        try withDirectory { dir in
            let url = dir.appendingPathComponent("park-\(pid)-abc123.sock")
            try withListener(url) { listener in
                let done = expectation(description: "bounded display request")
                let pid = self.pid
                DispatchQueue.global().async {
                    let result = AppController.requestDisplayRelease(url.path, pid: pid, timeoutMilliseconds: 500)
                    XCTAssertEqual(result, expected)
                    done.fulfill()
                }
                withConnection(listener) { peer in
                    guard inputReady(peer) else { return XCTFail("no menu request") }
                    var request: UInt8 = 0
                    XCTAssertEqual(Darwin.read(peer, &request, 1), 1)
                    XCTAssertEqual(request, UInt8(ascii: "R"))
                    switch reply {
                    case .byte(var byte):
                        var one: Int32 = 1
                        guard setsockopt(peer, SOL_SOCKET, SO_NOSIGPIPE, &one,
                                         socklen_t(MemoryLayout<Int32>.size)) == 0 else {
                            return XCTFail("cannot set SO_NOSIGPIPE: \(errno)")
                        }
                        XCTAssertEqual(Darwin.write(peer, &byte, 1), 1)
                    case .eof:
                        break
                    case .silence:
                        // Wait for the client's deadline with the peer open.
                        XCTAssertTrue(inputReady(peer))
                        XCTAssertEqual(Darwin.read(peer, &request, 1), 0)
                    }
                }
                wait(for: [done], timeout: 2)
            }
        }
    }

    func testOnlyPositiveAcknowledgementConfirmsRemoval() throws {
        try exchange(.byte(UInt8(ascii: "Y")), expected: true)
        try exchange(.byte(UInt8(ascii: "N")), expected: false)
        try exchange(.byte(UInt8(ascii: "?")), expected: false)
        try exchange(.eof, expected: false)
        try exchange(.silence, expected: false)
    }
}
