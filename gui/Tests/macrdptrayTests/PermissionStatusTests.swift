import Foundation
import XCTest
@testable import macrdptray

final class PermissionStatusTests: XCTestCase {
    // Use the test process as the only "server". No real TCC, launchd,
    // Keychain, or Application Support state is needed.
    private let pid = Int(ProcessInfo.processInfo.processIdentifier)
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent(UUID().uuidString, isDirectory: true)
    private var store: PermissionStore { PermissionStore(directory: directory) }
    private var statusURL: URL { directory.appendingPathComponent("permission-status.json") }
    private var requestURL: URL { directory.appendingPathComponent("permission-request.json") }

    override func setUpWithError() throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        addTeardownBlock { [directory] in
            try FileManager.default.removeItem(at: directory)
        }
    }

    private func report(checkedAt: Int = Int(Date().timeIntervalSince1970),
                        requestID: String = "", restartNeeded: Bool = false) throws {
        let status = PermissionSnapshot(pid: pid, screen: true, accessibility: false,
                                        checkedAt: checkedAt, requestID: requestID,
                                        restartNeeded: restartNeeded)
        try JSONEncoder().encode(status).write(to: statusURL, options: .atomic)
    }

    func testPassiveReadNeverCreatesRequests() throws {
        try report()
        let snapshot = try XCTUnwrap(store.read(pid: pid))
        XCTAssertTrue(snapshot.screen)
        XCTAssertFalse(snapshot.accessibility)
        XCTAssertTrue(snapshot.requestID.isEmpty)
        XCTAssertFalse(snapshot.restartNeeded)
        XCTAssertFalse(FileManager.default.fileExists(atPath: requestURL.path))
    }

    func testRejectsMissingStaleOrInvalidStatusWithoutWriting() throws {
        XCTAssertThrowsError(try store.request(.screen, pid: pid))
        try report()
        for other in [nil, 0, -1, pid + 1, Int.max] as [Int?] {
            XCTAssertNil(store.read(pid: other))
            XCTAssertThrowsError(try store.request(.accessibility, pid: other))
        }
        // Simulate a status from a previous process that had the same PID.
        try report(checkedAt: 1)
        XCTAssertNil(store.read(pid: pid))
        XCTAssertThrowsError(try store.request(.check, pid: pid))
        try report(requestID: "bad-id")
        XCTAssertNil(store.read(pid: pid))
        try Data("{".utf8).write(to: statusURL)
        XCTAssertThrowsError(try store.request(.screen, pid: pid))
        XCTAssertFalse(FileManager.default.fileExists(atPath: requestURL.path))
    }

    func testIgnoresLinksToOtherFiles() throws {
        try report()
        let other = directory.appendingPathComponent("other")
        try FileManager.default.moveItem(at: statusURL, to: other)
        try FileManager.default.createSymbolicLink(at: statusURL, withDestinationURL: other)
        XCTAssertNil(store.read(pid: pid))
        XCTAssertThrowsError(try store.request(.check, pid: pid))
        XCTAssertFalse(FileManager.default.fileExists(atPath: requestURL.path))
    }

    func testRequestsUseWireKeysAndDistinctIDsAndReadBackAcknowledgements() throws {
        try report()
        var ids = Set<String>()
        for action in [PermissionAction.check, .screen, .accessibility] {
            let id = try store.request(action, pid: pid)
            XCTAssertNotNil(UUID(uuidString: id))
            XCTAssertTrue(ids.insert(id).inserted)
            let data = try Data(contentsOf: requestURL)
            let request = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            XCTAssertEqual(request.count, 3)
            XCTAssertEqual(request["pid"] as? Int, pid)
            XCTAssertEqual(request["action"] as? String, action.rawValue)
            XCTAssertEqual(request["requestID"] as? String, id)
            XCTAssertNotEqual(store.read(pid: pid)?.requestID, id)
            try report(requestID: id, restartNeeded: true)
            let reply = try XCTUnwrap(store.read(pid: pid))
            XCTAssertEqual(reply.requestID, id)
            XCTAssertTrue(reply.restartNeeded)
        }
    }

    func testLegacyAndNewPermissionSnapshots() throws {
        try report(restartNeeded: true)
        let legacy = try XCTUnwrap(store.read(pid: pid))
        XCTAssertTrue(legacy.pendingRestart(.screen))
        XCTAssertFalse(legacy.pendingRestart(.accessibility))
        XCTAssertNil(legacy.freshCheckFailed)

        let response = """
        {"pid":\(pid),"checkedAt":\(Int(Date().timeIntervalSince1970)),"requestID":"",
         "screen":true,"accessibility":true,"restartNeeded":true,"screenRestartNeeded":false,
         "accessibilityRestartNeeded":true,"freshCheckFailed":false}
        """
        try Data(response.utf8).write(to: statusURL, options: .atomic)
        let current = try XCTUnwrap(store.read(pid: pid))
        XCTAssertFalse(current.pendingRestart(.screen))
        XCTAssertTrue(current.pendingRestart(.accessibility))
        XCTAssertTrue(current.pendingRestart(.check))
        XCTAssertEqual(current.freshCheckFailed, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: requestURL.path))
    }

    func testReturningFromSettingsWhileWaitingQueuesExactlyOneCheck() {
        var queue = PermissionQueue()
        XCTAssertFalse(queue.deferCheckIfBusy())
        queue.begin("prompt")
        XCTAssertTrue(queue.deferCheckIfBusy())
        XCTAssertTrue(queue.deferCheckIfBusy())
        XCTAssertFalse(queue.finish("older-request"))
        XCTAssertTrue(queue.waiting)
        XCTAssertTrue(queue.finish("prompt"))
        XCTAssertFalse(queue.waiting)
        XCTAssertFalse(queue.queuedCheck)
        queue.begin("check")
        XCTAssertFalse(queue.finish("prompt"))
        XCTAssertEqual(queue.id, "check")
        XCTAssertFalse(queue.finish("check"))
        XCTAssertFalse(queue.waiting)
    }

    func testOnlyExplicitRequestsOpenTheMatchingPrivacyPane() {
        XCTAssertNil(PermissionAction.check.privacyURL)
        // System Settings uses a nonhierarchical URL. Foundation can
        // return nil for .query even when the full pane URL is correct.
        XCTAssertEqual(PermissionAction.screen.privacyURL?.absoluteString,
                       "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        XCTAssertEqual(PermissionAction.accessibility.privacyURL?.absoluteString,
                       "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
    }
}
