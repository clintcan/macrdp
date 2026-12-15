import XCTest
@testable import macrdptray

final class LanguageTests: XCTestCase {
    func testDiscoveryAndFallback() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let folder = root.appendingPathComponent("fr.lproj")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try #""Hello" = "Bonjour";"#.write(to: folder.appendingPathComponent("Localizable.strings"),
                                             atomically: true, encoding: .utf8)
        let bundle = try XCTUnwrap(Language.discover(in: root)["fr"])
        XCTAssertEqual(bundle.localizedString(forKey: "Hello", value: "Hello", table: nil), "Bonjour")
        XCTAssertEqual(bundle.localizedString(forKey: "Display", value: "Display", table: nil), "Display")
        XCTAssertNil(Language(rawValue: "../en"))
        XCTAssertEqual(AppLanguage.text("%d of %@", in: .english, arguments: ["1", "50%"]), "1 of 50%")
    }

    func testSystemLanguageHonorsPreferredOrderScriptAndRegion() {
        XCTAssertEqual(Language.system.resolved(preferred: ["de"], available: ["ja", "en"]), .english)
        for (tags, choice): ([String], Language) in [
            (["fr-FR", "zh_HK", "en"], .traditional), (["zh-TW"], .traditional),
            (["zh-Hans-TW"], .simplified), (["zh-Hant-CN"], .traditional),
            (["zh-SG"], .simplified), (["ja-JP"], .japanese), (["en-GB", "ja"], .english),
            (["fr", "de"], .english), ([], .english)
        ] {
            XCTAssertEqual(Language.system.resolved(preferred: tags, available: ["en", "ja", "zh-Hans", "zh-Hant"]), choice)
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

    func testFormattingAndFallback() {
        XCTAssertEqual(AppLanguage.text("%@ of 3 complete", in: .simplified, arguments: ["2"]), "已完成 2 / 3")
        XCTAssertEqual(AppLanguage.text("%@ of 3 complete", in: .japanese, arguments: ["2"]), "3 項目中 2 項目完了")
        XCTAssertEqual(AppLanguage.text("Unknown %@ %@", in: .traditional, arguments: ["%@ ", "50%"]), "Unknown %@  50%")
    }

    func testVisibleSectionsAndGuideRespondToSwitchingInPlace() {
        let language = AppLanguage.shared
        let previous = language.choice
        defer { language.preview(previous) }
        for (option, title, action): (Language, String, String) in [
            (.simplified, "显示", "开始使用…"), (.traditional, "顯示器", "開始使用…"),
            (.japanese, "ディスプレイ", "設定ガイド…"), (.english, "Display", "Setup Guide…")
        ] {
            language.preview(option)
            XCTAssertEqual(SettingsSection.display.title, title)
            XCTAssertEqual(SetupText.guide, action)
        }
    }
}

private extension Language {
    static var simplified: Language { Language(rawValue: "zh-Hans")! }
    static var traditional: Language { Language(rawValue: "zh-Hant")! }
    static var japanese: Language { Language(rawValue: "ja")! }
}
