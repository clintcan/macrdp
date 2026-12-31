import XCTest
@testable import macrdptray

final class DisplayPolicyTests: XCTestCase {
    private let controller = AppController()

    func testImpliedGatherKeepsTheOptionalPreference() {
        let settings = SettingsModel(controller: controller, sample: ["VIRTUAL_DISPLAY": "1"])
        XCTAssertFalse(settings.moveWindows)
        settings.setPrimaryMode("detach")
        XCTAssertTrue(settings.windowMoveRequired)
        XCTAssertTrue(settings.moveWindowsBinding.wrappedValue)
        settings.moveWindowsBinding.wrappedValue = false
        XCTAssertTrue(settings.moveWindows)
        settings.setPrimaryMode("none")
        XCTAssertFalse(settings.moveWindows)
        settings.setBool("MAIN_DISPLAY_WHILE_CONNECTED", true)
        XCTAssertFalse(settings.windowMoveRequired)
        XCTAssertFalse(settings.moveWindows)
        settings.moveWindowsBinding.wrappedValue = true
        XCTAssertTrue(settings.moveWindows)
        settings.moveWindowsBinding.wrappedValue = false
        settings.setBool("MAIN_DISPLAY_WHILE_CONNECTED", false)
        XCTAssertFalse(settings.moveWindows)
        settings.moveWindowsBinding.wrappedValue = true
        settings.setPrimaryMode("detach")
        settings.setPrimaryMode("shield")
        XCTAssertFalse(settings.windowMoveRequired)
        XCTAssertTrue(settings.moveWindows)
        settings.setBool("VIRTUAL_DISPLAY", false)
        XCTAssertFalse(settings.moveWindows)
        XCTAssertFalse(settings.windowMoveRequired)
    }

    func testDetachSettingsSurviveNormalization() {
        let settings = SettingsModel(controller: controller, sample: ["VIRTUAL_DISPLAY": "1", "PRIMARY_MODE": "none"])
        settings.setPrimaryMode("detach")
        XCTAssertFalse(settings.bool("LOCK_ON_DISCONNECT"))
        settings.setBool("AUTO_UNLOCK", true)
        settings.setResolution("1280x720")
        XCTAssertFalse(settings.bool("LOCK_ON_DISCONNECT"))
        XCTAssertTrue(settings.bool("AUTO_UNLOCK"))
    }

    func testReleaseAfterLockRequiresOptInAndResetsWithParent() {
        let settings = SettingsModel(controller: controller, sample: ["VIRTUAL_DISPLAY": "1"])
        for mode in ["detach", "shield", "capture"] {
            settings.setPrimaryMode(mode)
            XCTAssertFalse(settings.disconnectLockEnabled)
            settings.releaseAfterLockBinding.wrappedValue = true
            XCTAssertFalse(settings.releaseAfterLockBinding.wrappedValue)
            settings.setBool("LOCK_ON_DISCONNECT", true)
            XCTAssertFalse(settings.releaseAfterLockBinding.wrappedValue)
            settings.releaseAfterLockBinding.wrappedValue = true
            XCTAssertTrue(settings.releaseAfterLock)
            settings.setBool("LOCK_ON_DISCONNECT", false)
            settings.releaseAfterLockBinding.wrappedValue = true
            XCTAssertFalse(settings.releaseAfterLock)
            settings.setBool("LOCK_ON_DISCONNECT", true)
            XCTAssertFalse(settings.releaseAfterLock)
            settings.releaseAfterLockBinding.wrappedValue = true
            settings.setPrimaryMode("none")
            settings.setPrimaryMode(mode)
            XCTAssertFalse(settings.releaseAfterLock)
        }
    }

    func testLegacyConfigAndNonNumericValuesFollowTheServer() {
        let settings = SettingsModel(controller: controller, sample: [
            "VIRTUAL_DISPLAY": "yes", "CAPTURE_PRIMARY": "on",
            "LOCK_ON_DISCONNECT": "true", "RELEASE_DISPLAY_AFTER_LOCK": "yes"
        ])
        XCTAssertTrue(settings.disconnectLockEnabled)
        XCTAssertTrue(settings.releaseAfterLock)
        settings.setBool("VIRTUAL_DISPLAY", false)
        XCTAssertFalse(settings.releaseAfterLock)
        XCTAssertEqual(settings.draft["RELEASE_DISPLAY_AFTER_LOCK"], "0")
        settings.revert()
        XCTAssertTrue(settings.releaseAfterLock)
        XCTAssertFalse(settings.isDirty)
    }

    func testRemoteDesktopPresetDoesNotEnableLockOrAutomaticRelease() {
        let settings = SettingsModel(controller: controller, sample: [:])
        settings.applyRemoteDesktopPreset()
        XCTAssertTrue(settings.windowMoveRequired)
        XCTAssertFalse(settings.disconnectLockEnabled)
        XCTAssertFalse(settings.releaseAfterLock)
    }
}
