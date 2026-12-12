import AppKit
import SwiftUI

enum Language: String, CaseIterable, Identifiable {
    case system, english = "en", simplified = "zh-Hans", traditional = "zh-Hant", japanese = "ja"

    var id: String { rawValue }

    // Names remain recognizable even when a different language was selected accidentally.
    var name: String {
        switch self {
        case .system: return L("System Default")
        case .english: return "English"
        case .simplified: return "简体中文"
        case .traditional: return "繁體中文"
        case .japanese: return "日本語"
        }
    }

    func resolved(preferred: [String] = Locale.preferredLanguages) -> Language {
        guard self == .system else { return self }
        for tag in preferred {
            let parts = tag.lowercased().split(whereSeparator: { $0 == "-" || $0 == "_" })
            switch parts.first {
            case "zh":
                if parts.contains("hans") { return .simplified }
                if parts.contains(where: { ["hant", "tw", "hk", "mo"].contains($0) }) { return .traditional }
                return .simplified
            case "en": return .english
            case "ja": return .japanese
            default: continue
            }
        }
        return .english
    }
}

/// English is the lookup key. The initializer requires a value for every other language.
struct Translation {
    let simplified: String
    let traditional: String
    let japanese: String

    init(_ simplified: String, _ traditional: String, _ japanese: String) {
        self.simplified = simplified
        self.traditional = traditional
        self.japanese = japanese
    }

    func value(for language: Language, key: String) -> String {
        switch language {
        case .simplified: return simplified
        case .traditional: return traditional
        case .japanese: return japanese
        case .system, .english: return key
        }
    }
}

final class AppLanguage: ObservableObject {
    static let shared = AppLanguage(defaults: .standard)
    static let key = "interfaceLanguage"
    static let changed = Notification.Name("macrdp.interfaceLanguageChanged")
    static let entries = CommonStrings.entries
        .merging(SettingsStrings.entries) { first, _ in first }
        .merging(TrayStrings.entries) { first, _ in first }

    @Published private(set) var choice: Language
    private let defaults: UserDefaults
    var effective: Language { choice.resolved() }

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
        let format = entries[key]?.value(for: language, key: key) ?? key
        guard !arguments.isEmpty else { return format }
        // Do not interpret percent signs in user data, technical labels or translations.
        let parts = format.components(separatedBy: "%@")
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

    func observeLanguage() {
        NotificationCenter.default.addObserver(self, selector: #selector(refreshLanguage(_:)),
                                               name: AppLanguage.changed, object: nil)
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
        }
    }
}
