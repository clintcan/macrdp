import Foundation
import XCTest
@testable import macrdptray

final class PermissionLayoutTests: XCTestCase {
    private func report(allowed: Bool = false, restricted: Bool? = false,
                        restart: Bool = false, failed: Bool = false) -> PermissionSnapshot {
        PermissionSnapshot(pid: 51, screen: true, accessibility: allowed, checkedAt: 123,
                           requestID: "", restartNeeded: restart, freshCheckFailed: failed,
                           idleApply: true, inputRestricted: restricted)
    }

    func testVersionBoundariesAndDragInstructions() {
        let language = AppLanguage.shared
        let previous = language.choice
        defer { language.preview(previous) }
        language.preview(.english)
        for (major, minor, patch, expected): (Int, Int, Int, PermissionLayout) in [
            (13, 0, 0, .classic), (26, 6, 1, .classic),
            (27, 0, 0, .deviceControl), (27, 2, 9, .deviceControl),
            (27, 3, 0, .protectionOverride), (27, 10, 0, .protectionOverride),
            (28, 0, 0, .protectionOverride)
        ] {
            let layout = PermissionLayout(OperatingSystemVersion(
                majorVersion: major, minorVersion: minor, patchVersion: patch))
            XCTAssertEqual(layout, expected)
            XCTAssertTrue(layout.addHint.lowercased().contains("drag"))
            XCTAssertEqual(layout.addHint.contains("file picker"), expected == .protectionOverride)
            XCTAssertTrue(layout.addHint.contains("+"))
            XCTAssertTrue(layout.addHint.contains("macrdp.app"))
        }
    }

    func testSwitchingLanguageUpdatesTitlesAndManualPathsInPlace() throws {
        let language = AppLanguage.shared
        let previous = language.choice
        defer { language.preview(previous) }
        let layout = PermissionLayout.protectionOverride
        let manual = SetupModel.Notice.settingsUnavailable(.accessibility)
        language.preview(.english)
        XCTAssertEqual(PermissionLayout.classic.inputTitle, "Accessibility")
        XCTAssertEqual(PermissionLayout.classic.screenTitle, "Screen Recording")
        XCTAssertEqual(PermissionLayout.deviceControl.inputTitle, "Device Control and Data Access")
        XCTAssertEqual(PermissionLayout.deviceControl.screenTitle, "Screen & System Audio Recording")
        XCTAssertEqual(layout.inputTitle, "System & App Protection Override")
        XCTAssertEqual(layout.screenTitle, "Screen & System Audio Recording")
        XCTAssertTrue(manual.message(layout: layout).contains(layout.inputTitle))

        language.preview(try XCTUnwrap(Language(rawValue: "zh-Hans")))
        XCTAssertEqual(PermissionLayout.classic.inputTitle, "辅助功能")
        XCTAssertEqual(PermissionLayout.deviceControl.inputTitle, "设备控制和数据访问")
        XCTAssertEqual(layout.inputTitle, "系统与 App 保护覆盖")
        XCTAssertEqual(layout.screenTitle, "录屏与系统录音")
        XCTAssertTrue(manual.message(layout: layout).contains(layout.inputTitle))
        XCTAssertTrue(SetupModel.Notice.settingsUnavailable(.screen).message(layout: layout)
            .contains(layout.screenTitle))
        XCTAssertTrue(layout.addHint.contains("拖"))
        XCTAssertTrue(layout.addHint.contains("文件选择窗口"))
    }

    func testStepsAreOnlyForUnverifiedOrMissingInputOnTheNewPane() {
        for layout in [PermissionLayout.classic, .deviceControl] {
            XCTAssertFalse(layout.showsSteps(for: .accessibility, report: report()))
        }
        let layout = PermissionLayout.protectionOverride
        for action in [PermissionAction.screen, .check, .apply] {
            XCTAssertFalse(layout.showsSteps(for: action, report: report()))
        }
        XCTAssertTrue(layout.showsSteps(for: .accessibility, report: nil))
        XCTAssertTrue(layout.showsSteps(for: .accessibility, report: report()))
        XCTAssertTrue(layout.showsSteps(for: .accessibility, report: report(restricted: true)))
        XCTAssertTrue(layout.showsSteps(for: .accessibility, report: report(allowed: true, failed: true)))
        XCTAssertTrue(layout.showsSteps(for: .accessibility, report: report(allowed: true, restricted: nil)))
        XCTAssertFalse(layout.showsSteps(for: .accessibility, report: report(allowed: true)))
        XCTAssertFalse(layout.showsSteps(for: .accessibility, report: report(allowed: true, restart: true)))
    }

    func testSetupActionRequiresMissingAccessOnTheCurrentServer() {
        let app = AppController()
        for layout in [PermissionLayout.classic, .deviceControl, .protectionOverride] {
            let model = SetupModel(controller: app, layout: layout)
            model.pid = 51
            XCTAssertFalse(model.offersInputSetup)
            model.snapshot = report()
            XCTAssertEqual(model.offersInputSetup, layout == .protectionOverride)
            XCTAssertTrue(model.canRequest(.accessibility))
            model.authBlocked = true
            XCTAssertFalse(model.offersInputSetup)
            model.authBlocked = false
            model.pid = 52
            XCTAssertFalse(model.offersInputSetup)
        }
    }

    func testRestrictedInputCannotPromptAgainOrApplyEvenWithPendingScreenAccess() {
        let app = AppController()
        let model = SetupModel(controller: app, layout: .protectionOverride)
        model.pid = 51
        model.snapshot = report(restricted: true, restart: true)
        XCTAssertTrue(model.inputRestricted)
        XCTAssertFalse(model.granted)
        XCTAssertFalse(model.offersInputSetup)
        XCTAssertFalse(model.canRequest(.accessibility))
        XCTAssertFalse(model.canRequest(.apply))
        XCTAssertTrue(model.canRequest(.check))
        let restriction = model.permissionHint
        XCTAssertNotNil(restriction)

        model.snapshot = report(restricted: true, failed: true)
        XCTAssertFalse(model.inputRestricted)
        XCTAssertFalse(model.offersInputSetup)
        XCTAssertFalse(model.canRequest(.accessibility))
        XCTAssertNotNil(model.note)
        XCTAssertNotEqual(model.permissionHint, restriction)

        model.snapshot = report(allowed: true, restart: true)
        XCTAssertFalse(model.inputRestricted)
        XCTAssertTrue(model.canRequest(.apply))
        XCTAssertFalse(model.offersInputSetup)
        model.snapshot = report(allowed: true)
        XCTAssertTrue(model.granted)
        XCTAssertFalse(model.inputUnverified)
        XCTAssertFalse(model.offersInputSetup)
        XCTAssertFalse(model.canRequest(.accessibility))
        XCTAssertNil(model.permissionHint)
    }

    func testLegacyAXGrantOnlyNeedsAnInputScopeWarningOnTheNewPane() {
        let app = AppController()
        for layout in [PermissionLayout.classic, .deviceControl, .protectionOverride] {
            let model = SetupModel(controller: app, layout: layout)
            model.pid = 51
            model.snapshot = report(allowed: true, restricted: nil)
            XCTAssertEqual(model.inputUnverified, layout == .protectionOverride)
            XCTAssertEqual(model.permissionHint != nil, layout == .protectionOverride)
            XCTAssertFalse(model.inputRestricted)
            XCTAssertFalse(model.offersInputSetup)
            XCTAssertFalse(model.canRequest(.accessibility))
            model.snapshot = report(restricted: nil)
            XCTAssertFalse(model.inputUnverified)
            XCTAssertEqual(model.offersInputSetup, layout == .protectionOverride)
        }
    }
}
