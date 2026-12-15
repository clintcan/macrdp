import AppKit
import SwiftUI

struct Language: RawRepresentable, Hashable, Identifiable {
    let rawValue: String
    var id: String { rawValue }

    private init(_ tag: String) { rawValue = tag }
    static let system = Language("system")
    static let english = Language("en")

    // The signed app has standard top-level lproj folders. SwiftPM preserves
    // their original BCP 47 spelling under Localizations for swift run/test.
    private static let bundles: [String: Bundle] = {
        if Bundle.main.bundleURL.pathExtension == "app", let url = Bundle.main.resourceURL {
            return discover(in: url)
        }
        return discover(in: Bundle.module.resourceURL!.appendingPathComponent("Localizations"))
    }()

    static func discover(in root: URL) -> [String: Bundle] {
        let urls = (try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)) ?? []
        var result: [String: Bundle] = [:]
        for url in urls where url.pathExtension == "lproj" {
            let tag = url.deletingPathExtension().lastPathComponent
            guard tag != "Base", tag != system.rawValue,
                  FileManager.default.fileExists(atPath: url.appendingPathComponent("Localizable.strings").path)
            else { continue }
            result[tag] = Bundle(url: url)
        }
        return result
    }

    static let allCases = [system] + bundles.keys.sorted().map { Language($0) }

    init?(rawValue: String) {
        guard rawValue == Self.system.rawValue || Self.bundles[rawValue] != nil else { return nil }
        self.init(rawValue)
    }

    var name: String {
        if self == .system { return L("System Default") }
        return Locale(identifier: rawValue).localizedString(forIdentifier: rawValue) ?? rawValue
    }

    private static let tags = bundles.keys.sorted()

    func resolved(preferred: [String] = Locale.preferredLanguages, available: [String] = tags) -> Language {
        guard self == .system else { return self }
        let tags = preferred.map { $0.replacingOccurrences(of: "_", with: "-") }
        // Foundation can return the first available language when none match.
        let candidates = ["en"] + available.filter { $0 != "en" }
        guard !tags.isEmpty, let tag = Bundle.preferredLocalizations(
            from: candidates, forPreferences: tags
        ).first else { return .english }
        return Language(rawValue: tag) ?? .english
    }

    func lookup(_ key: String) -> String {
        let fallback = Self.bundles["en"]?.localizedString(forKey: key, value: key, table: nil) ?? key
        return Self.bundles[rawValue]?.localizedString(forKey: key, value: fallback, table: nil) ?? fallback
    }
}

final class AppLanguage: ObservableObject {
    static let shared = AppLanguage(defaults: .standard)
    static let key = "interfaceLanguage"
    static let changed = Notification.Name("macrdp.interfaceLanguageChanged")
    @Published private(set) var choice: Language
    private let defaults: UserDefaults
    private static let systemLanguage = Language.system.resolved()
    var effective: Language { choice == .system ? Self.systemLanguage : choice }

    init(defaults: UserDefaults) {
        self.defaults = defaults
        choice = Language(rawValue: defaults.string(forKey: Self.key) ?? "") ?? .system
    }

    func select(_ newChoice: Language) {
        guard choice != newChoice else { return }
        defaults.set(newChoice.rawValue, forKey: Self.key)
        choice = newChoice
        NotificationCenter.default.post(name: Self.changed, object: self)
    }

    // Render sample configurations without mutating the user's saved preference.
    func preview(_ value: Language) { choice = value }

    static func text(_ key: String, in language: Language, arguments: [String] = []) -> String {
        let format = language.lookup(key)
        guard !arguments.isEmpty else { return format }
        // Do not interpret percent signs in user data, technical labels or translations.
        let parts = format.replacingOccurrences(of: "%d", with: "%@").components(separatedBy: "%@")
        guard parts.count == arguments.count + 1 else { return key }
        return zip(arguments, parts.dropFirst()).reduce(parts[0]) { $0 + $1.0 + $1.1 }
    }
}

func L(_ key: String, _ arguments: String...) -> String {
    AppLanguage.text(key, in: AppLanguage.shared.effective, arguments: arguments)
}

struct LanguagePicker: View {
    @ObservedObject private var language = AppLanguage.shared

    var body: some View {
        Menu {
            Picker(L("Language"), selection: Binding(get: { language.choice }, set: language.select)) {
                ForEach(Language.allCases) { option in
                    Text(verbatim: option.name).tag(option)
                }
            }
            .pickerStyle(.inline)
            .labelsHidden()
        } label: {
            Label(language.choice == .system ? L("Language") : language.choice.name,
                  systemImage: "globe")
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
        .accessibilityLabel(L("Language"))
        .help(L("Language"))
    }
}

extension AppController {
    func languageMenuItem() -> NSMenuItem {
        let parent = NSMenuItem(title: L("Language"), action: nil, keyEquivalent: "")
        parent.image = NSImage(systemSymbolName: "globe", accessibilityDescription: nil)
        let menu = NSMenu(title: parent.title)
        for option in Language.allCases {
            let item = NSMenuItem(title: option.name, action: #selector(selectLanguage(_:)), keyEquivalent: "")
            item.representedObject = option.rawValue
            item.target = self
            item.state = option == AppLanguage.shared.choice ? .on : .off
            menu.addItem(item)
        }
        parent.submenu = menu
        return parent
    }

    @objc private func selectLanguage(_ sender: NSMenuItem) {
        guard let raw = sender.representedObject as? String, let choice = Language(rawValue: raw) else { return }
        AppLanguage.shared.select(choice)
    }

    func observeAppearanceAndLanguage() {
        NotificationCenter.default.addObserver(self, selector: #selector(refreshLanguage(_:)),
                                               name: AppLanguage.changed, object: nil)
        guard Bundle.main.url(forResource: "macrdp-icon", withExtension: "png") != nil else { return }
        appearanceObservation = NSApp.observe(\.effectiveAppearance, options: [.initial, .new]) { app, _ in
            let dark = app.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            app.applicationIconImage = AdaptiveAppIcon.image(for: Bundle.main.bundleURL, dark: dark)
        }
    }

    @objc private func refreshLanguage(_ notification: Notification) {
        // A menu selection can still be tracking its old items. Replace it on the next turn.
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.installMainMenu()
            self.rebuildMenu()
            self.refreshGlyph()
            self.settingsWindowController?.window?.title = L("macrdp Settings")
            self.aboutWindowController?.window?.title = L("About macrdp")
            self.setupWindowController?.window?.title = L("Set up macrdp")
        }
    }
}
