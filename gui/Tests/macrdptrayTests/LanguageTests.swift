import XCTest
@testable import macrdptray

final class LanguageTests: XCTestCase {
    func testSystemLanguageHonorsPreferredOrderScriptAndRegion() {
        for (tags, choice): ([String], Language) in [
            (["fr-FR", "zh_HK", "en"], .traditional), (["zh-TW"], .traditional),
            (["zh-Hans-TW"], .simplified), (["zh-Hant-CN"], .traditional),
            (["zh-SG"], .simplified), (["ja-JP"], .japanese), (["en-GB", "ja"], .english),
            (["fr", "de"], .english), ([], .english)
        ] {
            XCTAssertEqual(Language.system.resolved(preferred: tags), choice)
            XCTAssertEqual(Language.japanese.resolved(preferred: tags), .japanese)
        }
    }

    func testChoiceSurvivesRelaunchAndDoesNotChangeSettingsDraft() throws {
        let suite = "macrdp.test.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("unknown", forKey: AppLanguage.key)
        let language = AppLanguage(defaults: defaults)
        XCTAssertEqual(language.choice, .system)
        let controller = AppController()
        let settings = SettingsModel(controller: controller, sample: ["VIRTUAL_DISPLAY": "1"])
        settings.section = .display
        settings.setResolution("1280x720")
        let draft = settings.draft
        for option in Language.allCases.reversed() {
            language.select(option)
            XCTAssertEqual(AppLanguage(defaults: defaults).choice, option)
            XCTAssertEqual(settings.draft, draft)
            XCTAssertEqual(settings.section, .display)
            XCTAssertTrue(settings.isDirty)
        }
    }

    func testAllTranslationsPreservePlaceholders() {
        let entries = AppLanguage.entries
        XCTAssertEqual(entries.count, CommonStrings.entries.count + SettingsStrings.entries.count + TrayStrings.entries.count)
        for (key, translation) in entries {
            for option in Language.allCases where option != .system {
                let actual = translation.value(for: option, key: key)
                XCTAssertFalse(actual.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, key)
                XCTAssertEqual(actual.components(separatedBy: "%@").count, key.components(separatedBy: "%@").count, key)
            }
        }
        XCTAssertEqual(AppLanguage.text("Ceiling %@ Mbps", in: .simplified, arguments: ["2"]), "上限 2 Mbps")
        XCTAssertEqual(AppLanguage.text("Ceiling %@ Mbps", in: .japanese, arguments: ["2"]), "上限 2 Mbps")
        XCTAssertEqual(AppLanguage.text("Unknown %@ %@", in: .traditional, arguments: ["%@ ", "50%"]), "Unknown %@  50%")
    }

    func testVisibleSectionsAndMenuRespondToSwitchingInPlace() {
        let language = AppLanguage.shared
        let previous = language.choice
        defer { language.preview(previous) }
        for (option, title, action): (Language, String, String) in [
            (.simplified, "显示", "启动并完成首次设置"), (.traditional, "顯示器", "啟動並完成初次設定"),
            (.japanese, "ディスプレイ", "初期設定して起動"), (.english, "Display", "Start (first run sets up)")
        ] {
            language.preview(option)
            XCTAssertEqual(SettingsSection.display.title, title)
            XCTAssertEqual(L("Start (first run sets up)"), action)
        }
    }
}
