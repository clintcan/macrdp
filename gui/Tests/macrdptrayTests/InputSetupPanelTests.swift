import AppKit
import XCTest
@testable import macrdptray

final class InputSetupPanelTests: XCTestCase {
    @MainActor
    func testCopyUsesTheExactServerPathAndNeverWritesInvalidTargets() async throws {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let path = "/Volumes/Work 100%/远程 #2/macrdp.app"
        let server = URL(fileURLWithPath: path, isDirectory: true)
        XCTAssertTrue(CopyServerPath.copy(server, to: board))
        XCTAssertEqual(board.string(forType: .string), path)
        XCTAssertNil(board.string(forType: .fileURL))
        let count = board.changeCount
        let remote = try XCTUnwrap(URL(string: "https://example.org/macrdp.app"))
        for invalid in [remote, URL(fileURLWithPath: "/Applications/macrdpController.app"),
                        server.appendingPathComponent("Contents/MacOS/macrdp")] {
            XCTAssertFalse(CopyServerPath.copy(invalid, to: board))
            XCTAssertEqual(board.changeCount, count)
        }
    }

    @MainActor
    func testFloatingGuideDoesNotActivateOrOutliveTheSetupFlow() async {
        _ = NSApplication.shared
        let controller = AppController()
        let model = SetupModel(controller: controller, layout: .protectionOverride)
        let panel = InputSetupPanel(model: model)
        controller.inputPanel = panel
        XCTAssertTrue(panel.styleMask.contains([.nonactivatingPanel, .closable]))
        XCTAssertTrue(panel.isFloatingPanel)
        XCTAssertFalse(panel.isKeyWindow)
        model.dismissed()
        XCTAssertNil(controller.inputPanel)
        XCTAssertFalse(panel.isVisible)
    }
}
