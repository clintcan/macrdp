import XCTest
@testable import macrdptray

final class ProgressiveTests: XCTestCase {
    func testOptInSurvivesTemporaryExclusion() {
        let controller = AppController()
        let model = SettingsModel(controller: controller, sample: ["ENABLE_UDP_MULTITRANSPORT": "1"])
        XCTAssertFalse(model.progressiveBinding.wrappedValue)
        model.progressiveBinding.wrappedValue = true
        XCTAssertTrue(model.progressiveBinding.wrappedValue)
        model.setBool("UDP_MIGRATE_EGFX", true)
        XCTAssertFalse(model.progressiveAllowed)
        XCTAssertFalse(model.progressiveBinding.wrappedValue)
        XCTAssertTrue(model.bool("ENABLE_PROGRESSIVE"))
        model.setBool("UDP_MIGRATE_EGFX", false)
        XCTAssertTrue(model.progressiveBinding.wrappedValue)
    }

    func testIncompatibleCaptureOptions() {
        let controller = AppController()
        for config in [["ENABLE_H264": "0"], ["MULTI_MONITOR": "1"], ["CAPTURE_NV12": "1"],
                       ["EXTRA_FLAGS": "--udp-migrate-egfx"]] {
            let model = SettingsModel(controller: controller, sample: config)
            XCTAssertFalse(model.progressiveAllowed)
        }
    }

    func testOptInUsesTheSameBooleanSpellingsAsTheServer() {
        let controller = AppController()
        for value in ["0", "off", "no", "false", "maybe", ""] {
            let model = SettingsModel(controller: controller, sample: ["ENABLE_PROGRESSIVE": value])
            XCTAssertFalse(model.progressiveBinding.wrappedValue, value)
        }
        let model = SettingsModel(controller: controller, sample: ["ENABLE_PROGRESSIVE": "Yes"])
        XCTAssertTrue(model.progressiveBinding.wrappedValue)
        model.setBool("ENABLE_H264", false)
        XCTAssertFalse(model.progressiveBinding.wrappedValue)
        model.progressiveBinding.wrappedValue = false
        XCTAssertTrue(model.bool("ENABLE_PROGRESSIVE"))
        model.setBool("ENABLE_H264", true)
        XCTAssertTrue(model.progressiveBinding.wrappedValue)
    }
}
