import AppKit
import XCTest
@testable import macrdptray

final class ServerAppDragTests: XCTestCase {
    @MainActor
    func testFileDragPreservesTheBundleURL() async throws {
        let url = URL(fileURLWithPath: "/Applications/远程 桌面/macrdp.app", isDirectory: true)
        let item = try XCTUnwrap(ServerAppDrag.pasteboardItem(for: url))
        XCTAssertEqual(item.types, [.fileURL])
        let encoded = try XCTUnwrap(item.string(forType: .fileURL))
        XCTAssertEqual(URL(string: encoded), url)
        XCTAssertNil(ServerAppDrag.pasteboardItem(for: url.appendingPathComponent("Contents/MacOS/macrdp")))
        XCTAssertNil(ServerAppDrag.pasteboardItem(for: URL(string: "https://example.org/macrdp.app")!))
    }

    @MainActor
    func testExternalDragCannotMoveOrDeleteTheApp() async {
        let allowed = ServerAppDrag.operations(for: .outsideApplication)
        XCTAssertTrue(allowed.contains(.copy))
        XCTAssertTrue(allowed.intersection([.move, .delete]).isEmpty)
        XCTAssertTrue(ServerAppDrag.operations(for: .withinApplication).isEmpty)
    }
}
