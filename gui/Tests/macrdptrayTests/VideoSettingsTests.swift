import XCTest
@testable import macrdptray

final class VideoSettingsTests: XCTestCase {
    func testTurningOffH264ClearsOnlyVideoMigration() {
        let controller = AppController()
        let model = SettingsModel(controller: controller, sample: [
            "ENABLE_UDP_MULTITRANSPORT": "1", "UDP_MIGRATE_EGFX": "1", "ENABLE_H264": "1",
        ])

        model.boolBinding("ENABLE_H264", default: true).wrappedValue = false
        XCTAssertFalse(model.bool("ENABLE_H264", default: true))
        XCTAssertFalse(model.bool("UDP_MIGRATE_EGFX"))
        XCTAssertTrue(model.bool("ENABLE_UDP_MULTITRANSPORT"))
        XCTAssertTrue(model.isDirty)

        model.setBool("UDP_MIGRATE_EGFX", true)
        XCTAssertTrue(model.bool("ENABLE_H264"))
        XCTAssertFalse(model.isDirty)
    }

    func testTurningOffH264LeavesAbsentMigrationKeyAlone() {
        let controller = AppController()
        let model = SettingsModel(controller: controller, sample: [:])
        model.setBool("ENABLE_H264", false)
        XCTAssertEqual(model.draft, ["ENABLE_H264": "0"])
    }
}
