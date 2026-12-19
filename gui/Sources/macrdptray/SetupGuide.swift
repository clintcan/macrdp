import AppKit
import SwiftUI

/// Both windows describe an active grant, a grant pending restart, and an
/// inconclusive recheck the same way. Only a missing grant needs a request.
struct PermissionActions: View {
    @ObservedObject var model: SetupModel
    let action: PermissionAction

    @ObservedObject var language = AppLanguage.shared

    private func label(_ title: String, _ symbol: String, _ color: Color) -> some View {
        Label {
            Text(title).foregroundStyle(.secondary)
        } icon: {
            Image(systemName: symbol).foregroundColor(color)
        }
    }

    @ViewBuilder private var status: some View {
        let granted = action == .screen ? model.snapshot?.screen : model.snapshot?.accessibility
        if action == .screen && model.snapshot?.captureRetryPending == true {
            label(L("Unconfirmed"), "clock.fill", .orange)
        } else if action == .accessibility && model.inputRestricted {
            label(L("Limited"), "exclamationmark.circle.fill", .orange)
        } else if action == .accessibility && model.inputUnverified && !model.needsRestart {
            label(L("Unconfirmed"), "questionmark.circle", .secondary)
        } else if granted == true {
            if model.snapshot?.pendingRestart(action) == true {
                label(L("Allowed, restart required"), "clock.fill", .orange)
            } else {
                label(L("Allowed"), "checkmark.circle.fill", .green)
            }
        } else if model.checkFailed {
            label(L("Unconfirmed"), "questionmark.circle", .secondary)
        } else if granted == false {
            Image(systemName: "exclamationmark.circle.fill").foregroundColor(.orange)
                .accessibilityLabel(L("Needs access"))
            if action == .screen || model.layout != .protectionOverride {
                Button(L("Ask Again")) { model.request(action) }
                    .buttonStyle(.link)
                    .disabled(!model.canRequest(action))
                    .help(L("Request access and open System Settings. macOS may only show the first prompt."))
            }
        } else {
            label(L("Unchecked"), "circle.dashed", .secondary)
        }
    }

    var body: some View {
        HStack(spacing: 10) {
            HStack(spacing: 5) { status }
                .font(.callout.weight(.medium)).fixedSize()
            if action == .accessibility && model.offersInputSetup {
                Button(L("Set Up…")) { model.request(.accessibility) }
                    .help(L("Request access for macrdp.app and show the steps in System Settings."))
            } else {
                Button(L("Open Settings")) { model.openPrivacy(action) }
                    .accessibilityLabel(L("Open %@ settings", action == .screen
                                          ? model.layout.screenTitle : model.layout.inputTitle))
            }
        }
    }
}

struct GuidePreference: View {
    @AppStorage(PermissionFlow.suppressKey) private var suppressed = false
    var body: some View {
        Toggle(L("Don’t show the setup guide automatically"), isOn: $suppressed)
            .toggleStyle(.checkbox)
    }
}

/// Both permissions belong to the signed server, even when the controller
/// is the app opening System Settings.
struct SetupGuide: View {
    @ObservedObject var model: SetupModel

    @ObservedObject var language = AppLanguage.shared
    @Environment(\.colorScheme) private var scheme
    private var progress: String {
        if model.granted && model.needsRestart { return L("Restart required") }
        let report = model.snapshot
        let steps = [model.running,
                     report?.screen == true && report?.captureRetryPending != true && report?.pendingRestart(.screen) != true,
                     report?.accessibility == true && !model.inputUnverified && report?.pendingRestart(.accessibility) != true]
            .filter { $0 }.count
        return L("%@ of 3 complete", String(steps))
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                Text(L("Set up remote desktop"))
                    .font(.system(size: 23, weight: .bold))
                Spacer(minLength: 6)
                LanguagePicker()
                    .font(.callout)
                Text(progress)
                    .font(.callout.weight(.medium)).foregroundStyle(.secondary)
            }
            Text(L("Reopen this guide anytime from the display icon in the menu bar."))
                .foregroundStyle(.secondary)
        }
    }

    private var server: some View {
        HStack(spacing: 12) {
            Image(systemName: "desktopcomputer").font(.title2).frame(width: 28)
                .foregroundColor(.accentColor)
            VStack(alignment: .leading, spacing: 4) {
                Text(L("Start the macrdp server")).font(.headline).foregroundStyle(.primary)
                if model.appURL == nil {
                    Text(L("Keep macrdp.app and the controller in the same folder."))
                } else if model.authBlocked {
                    Text(L("Update the Mac login password in your Keychain."))
                } else if model.running {
                    Text(L("Remote sign-in uses your Mac account."))
                } else {
                    Text(L("First start saves your Mac login password in your Keychain."))
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .font(.callout).foregroundStyle(.secondary)
            Spacer(minLength: 6)
            if model.running {
                HStack(spacing: 5) {
                    Image(systemName: "checkmark.circle.fill").foregroundColor(.green)
                    Text(L("Running")).foregroundStyle(.secondary)
                }
                .font(.callout.weight(.medium)).fixedSize()
            } else {
                Button(model.authBlocked ? L("Update Password") : L("Start Server")) {
                    model.start()
                }
                .buttonStyle(.borderedProminent)
                .disabled(model.appURL == nil)
            }
        }
        .padding(.horizontal, 15).padding(.vertical, 14)
        .background(card)
    }

    private var card: some View {
        RoundedRectangle(cornerRadius: 12, style: .continuous)
            .fill(Color(nsColor: .controlBackgroundColor))
            .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color(nsColor: .separatorColor), lineWidth: 0.6))
    }

    @ViewBuilder private var serverIcon: some View {
        if let url = model.appURL {
            if model.layout.supportsDrag {
                ServerAppDrag(url: url).id(language.choice)
                    .frame(width: 72, height: 72)
                    .background(Color.accentColor.opacity(0.06), in: RoundedRectangle(cornerRadius: 14))
                    .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(
                        Color.accentColor.opacity(0.55), style: StrokeStyle(lineWidth: 1.2, dash: [4, 3])))
            } else {
                Image(nsImage: AdaptiveAppIcon.image(for: url, dark: scheme == .dark))
                    .resizable().frame(width: 50, height: 50)
                    .accessibilityHidden(true)
            }
        } else {
            Image(systemName: "questionmark.app.dashed")
                .font(.largeTitle).foregroundStyle(.secondary)
        }
    }

    private var serverHint: some View {
        HStack(spacing: 14) {
            serverIcon
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    Text("macrdp.app").font(.headline)
                    if let url = model.appURL {
                        if !model.layout.supportsDrag {
                            CopyServerPath(url: url).buttonStyle(.link).font(.callout)
                        }
                        Button(L("Show in Finder")) {
                            NSWorkspace.shared.activateFileViewerSelecting([url])
                        }
                        .buttonStyle(.link).font(.callout)
                    }
                }
                Text(model.granted && !model.inputUnverified
                     ? L("Both permissions are enabled for macrdp.app. You can review them in System Settings.")
                     : model.layout.addHint)
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
        }
        .padding(15)
    }

    private func permission(_ action: PermissionAction) -> some View {
        let screen = action == .screen
        return HStack(spacing: 12) {
            Image(systemName: screen ? "rectangle.dashed.badge.record" :
                  (model.layout == .classic ? "accessibility" : "keyboard"))
                .font(.title2).foregroundColor(.accentColor).frame(width: 28)
            VStack(alignment: .leading, spacing: 4) {
                Text(screen ? model.layout.screenTitle : model.layout.inputTitle)
                    .font(.headline).fixedSize(horizontal: false, vertical: true)
                Text(screen ? screenHint
                            : L("Use the remote keyboard and mouse"))
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 2)
            PermissionActions(model: model, action: action).fixedSize()
        }
        .padding(.horizontal, 15).padding(.vertical, 13)
    }

    private var screenHint: String {
        if !model.layout.supportsDrag && model.snapshot?.screen == false {
            return L("Use + to add macrdp.app, then turn on its switch.")
        }
        return L("Share the desktop")
    }

    private var hint: String {
        if let hint = model.permissionHint { return hint }
        if model.granted {
            return L("Permissions are ready. Review the address and network access in Connection settings.")
        }
        if model.running && model.snapshot == nil {
            return L("Waiting for a permission report. For older servers, check System Settings.")
        }
        return L("Start the server to check access. Network access stays off by default.")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            header
            server
            VStack(alignment: .leading, spacing: 9) {
                HStack {
                    Text(L("Allow access to this Mac")).font(.headline)
                    Spacer()
                    Button { model.request(.check) } label: {
                        Label(L("Recheck"), systemImage: "arrow.clockwise")
                    }
                    .buttonStyle(.link).disabled(!model.canRequest(.check))
                }
                VStack(spacing: 0) {
                    serverHint
                    Divider()
                    permission(.screen)
                    Divider().padding(.leading, 55)
                    permission(.accessibility)
                }
                .background(card)
                Text(hint).font(.callout).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(minHeight: 34, alignment: .topLeading)
            }
            GuidePreference()
            HStack {
                Button(L("Connection Settings…")) { model.showConnection() }
                Spacer()
                if model.running && (model.checkFailed || model.needsRestart && model.granted) {
                    Button(L("Restart Server…")) { model.restart() }
                }
                Button(model.running && model.granted && !model.needsRestart ? L("Done") : L("Later")) {
                    model.controller.setupWindowController?.close()
                }
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(.horizontal, 24).padding(.vertical, 20)
        .frame(width: 560)
        .environment(\.locale, Locale(identifier: language.effective.rawValue))
        .background(Color(nsColor: .windowBackgroundColor))
    }
}
