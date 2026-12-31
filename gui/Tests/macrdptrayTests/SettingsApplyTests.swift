import XCTest
import Combine
@testable import macrdptray

final class SettingsApplyTests: XCTestCase {
    private let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)

    override func tearDown() {
        try? FileManager.default.removeItem(at: url)
        super.tearDown()
    }

    func testApplyKeepsNewEditsAndOnlyRestartsOnce() throws {
        let controller = AppController()
        let model = SettingsModel(controller: controller, sample: ["A": "0"])
        try "# user\nA=0\nBIND=[::1]:4300\n".write(to: url, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        let gate = DispatchSemaphore(value: 0)
        let done = expectation(description: "new listener")
        var pid = 101
        let apply = SettingsApply(url: url, pid: { pid }, restart: {
            XCTAssertFalse(Thread.isMainThread)
            XCTAssertEqual(pid, 101)
            XCTAssertEqual(gate.wait(timeout: .now() + 3), .success)
            pid = 102
            return true
        }, listening: { new, port in new == 102 && port == 4300 })
        let token = model.$applyState.sink { state in
            XCTAssertTrue(Thread.isMainThread)
            if state == .restarting {
                XCTAssertEqual(model.saved["A"], "1")
                model.draft["A"] = "2"
                gate.signal()
            }
            if state == .restarted { done.fulfill() }
        }
        defer { token.cancel() }
        model.draft["A"] = "1"
        model.draft["B"] = "yes\n"
        model.apply(using: apply)
        model.apply(using: apply)
        XCTAssertTrue(controller.pendingSettings === model)
        wait(for: [done], timeout: 5)
        XCTAssertNil(controller.pendingSettings)
        XCTAssertEqual(model.draft["A"], "2")
        XCTAssertTrue(model.isDirty)
        XCTAssertEqual(try String(contentsOf: url), "# user\nA=1\nBIND=[::1]:4300\nB=yes\n")
        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        XCTAssertEqual(attrs[.posixPermissions] as? Int, 0o600)
    }

    func testFailedSaveRetainsDraftAndSkipsRestart() {
        let controller = AppController()
        let model = SettingsModel(controller: controller, sample: [:])
        let done = expectation(description: "save failed")
        let token = model.$applyState.sink { if $0 == .saveFailed { done.fulfill() } }
        defer { token.cancel() }
        model.draft["A"] = "1"
        model.apply(using: SettingsApply(url: url, pid: { XCTFail(); return nil },
                                         restart: { XCTFail(); return false },
                                         listening: { _, _ in XCTFail(); return false }))
        wait(for: [done], timeout: 3)
        XCTAssertTrue(model.isDirty)
        XCTAssertNil(controller.pendingSettings)
    }

    func testStoppedFailedAndUnconfirmedAreDistinct() {
        func result(_ before: Int?, _ after: Int?, _ success: Bool, _ listener: Bool) -> ApplyState {
            var pid = before
            return SettingsApply(url: url, pid: { pid }, restart: {
                XCTAssertNotNil(before)
                pid = after
                return success
            }, listening: { _, _ in listener }).activate([:], timeout: 0)
        }
        XCTAssertEqual(result(nil, nil, true, false), .stopped)
        XCTAssertEqual(result(3, 3, false, true), .restartFailed)
        XCTAssertEqual(result(3, 3, true, true), .unconfirmed)
        XCTAssertEqual(result(3, 4, true, false), .unconfirmed)
        XCTAssertEqual(result(3, 4, true, true), .restarted)
    }
}
