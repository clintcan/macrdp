import AppKit
import SwiftUI

/// Both windows describe an active grant, a grant pending restart, and an
/// inconclusive recheck the same way. Only a missing grant needs a request.
struct PermissionActions: View {
    @ObservedObject var model: SetupModel
    let action: PermissionAction

    private func label(_ title: String, _ symbol: String, _ color: Color) -> some View {
        Label {
            Text(title).foregroundStyle(.secondary)
        } icon: {
            Image(systemName: symbol).foregroundColor(color)
        }
    }

    @ViewBuilder private var status: some View {
        let granted = action == .screen ? model.snapshot?.screen : model.snapshot?.accessibility
        if granted == true {
            if model.snapshot?.pendingRestart(action) == true {
                label("Allowed, restart required", "clock.fill", .orange)
            } else {
                label("Allowed", "checkmark.circle.fill", .green)
            }
        } else if model.checkFailed {
            label("Unconfirmed", "questionmark.circle", .secondary)
        } else if granted == false {
            Image(systemName: "exclamationmark.circle.fill").foregroundColor(.orange)
                .accessibilityLabel("Needs access")
            Button("Ask Again") { model.request(action) }
                .buttonStyle(.link)
                .disabled(!model.canRequest(action))
                .help("Request access and open System Settings. macOS may only show the first prompt.")
        } else {
            label("Unchecked", "circle.dashed", .secondary)
        }
    }

    var body: some View {
        HStack(spacing: 10) {
            HStack(spacing: 5) { status }
                .font(.callout.weight(.medium)).fixedSize()
            Button("Open Settings") { model.openPrivacy(action) }
                .accessibilityLabel(action == .screen ? "Open Screen Recording settings"
                                                      : "Open Accessibility settings")
        }
    }
}

/// One page so the user can see which app to drag while either pane is open.
struct SetupGuide: View {
    @ObservedObject var model: SetupModel

    private var progress: String {
        if model.granted && model.needsRestart { return "Restart required" }
        let report = model.snapshot
        let steps = [model.running,
                     report?.screen == true && report?.pendingRestart(.screen) != true,
                     report?.accessibility == true && report?.pendingRestart(.accessibility) != true]
            .filter { $0 }.count
        return "\(steps) of 3 complete"
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                Text("Set up remote desktop")
                    .font(.system(size: 23, weight: .bold))
                Spacer(minLength: 6)
                Text(progress)
                    .font(.callout.weight(.medium)).foregroundStyle(.secondary)
            }
            Text("Reopen this guide anytime from the display icon in the menu bar.")
                .foregroundStyle(.secondary)
        }
    }

    private var server: some View {
        HStack(spacing: 12) {
            Image(systemName: "desktopcomputer").font(.title2).frame(width: 28)
                .foregroundColor(.accentColor)
            VStack(alignment: .leading, spacing: 4) {
                Text("Start the macrdp server").font(.headline).foregroundStyle(.primary)
                if model.appURL == nil {
                    Text("Keep macrdp.app and the controller in the same folder.")
                } else if model.authBlocked {
                    Text("Update the Mac login password in your Keychain.")
                } else if model.running {
                    Text("Remote sign-in uses your Mac account.")
                } else {
                    Text("First start saves your Mac login password in your Keychain.")
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .font(.callout).foregroundStyle(.secondary)
            Spacer(minLength: 6)
            if model.running {
                HStack(spacing: 5) {
                    Image(systemName: "checkmark.circle.fill").foregroundColor(.green)
                    Text("Running").foregroundStyle(.secondary)
                }
                .font(.callout.weight(.medium)).fixedSize()
            } else {
                Button(model.authBlocked ? "Update Password" : "Start Server") {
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

    private var dragHint: some View {
        HStack(spacing: 14) {
            Group {
                if let url = model.appURL {
                    ServerAppDrag(url: url)
                } else {
                    Image(systemName: "questionmark.app.dashed")
                        .font(.largeTitle).foregroundStyle(.secondary)
                }
            }
            .frame(width: 72, height: 72)
            .background(Color.accentColor.opacity(0.06), in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(
                Color.accentColor.opacity(0.55), style: StrokeStyle(lineWidth: 1.2, dash: [4, 3])))
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    Text("macrdp.app").font(.headline)
                    if let url = model.appURL {
                        Button("Show in Finder") {
                            NSWorkspace.shared.activateFileViewerSelecting([url])
                        }
                        .buttonStyle(.link).font(.callout)
                    }
                }
                Text(model.granted
                     ? "Both permissions are enabled for macrdp.app. You can review them in System Settings."
                     : "Open each pane below. Drag this icon into its list or use + to add macrdp.app, then turn on the switch.")
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
        }
        .padding(15)
    }

    private func permission(_ action: PermissionAction) -> some View {
        let screen = action == .screen
        return HStack(spacing: 12) {
            Image(systemName: screen ? "rectangle.dashed.badge.record" : "accessibility")
                .font(.title2).foregroundColor(.accentColor).frame(width: 28)
            VStack(alignment: .leading, spacing: 4) {
                Text(screen ? "Screen Recording" : "Accessibility")
                    .font(.headline)
                Text(screen ? "Share the desktop"
                            : "Use the remote keyboard and mouse")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Spacer(minLength: 2)
            PermissionActions(model: model, action: action).fixedSize()
        }
        .padding(.horizontal, 15).padding(.vertical, 13)
    }

    private var hint: String {
        if let note = model.note { return note }
        if model.waiting { return "Waiting for the server to check access…" }
        if model.needsRestart {
            if !model.granted {
                return "Turn on both permissions, then restart once. Active clients will disconnect."
            }
            return "Restart to apply changed permissions. This disconnects active clients."
        }
        if model.granted {
            return "Permissions are ready. Review the address and network access in Connection settings."
        }
        if model.running && model.snapshot == nil {
            return "Waiting for a permission report. For older servers, check System Settings."
        }
        return model.running
            ? "macOS may only show the first prompt. Enable macrdp in System Settings, then click Recheck."
            : "Start the server to check access. Network access stays off by default."
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            header
            server
            VStack(alignment: .leading, spacing: 9) {
                HStack {
                    Text("Allow access to this Mac").font(.headline)
                    Spacer()
                    Button { model.request(.check) } label: {
                        Label("Recheck", systemImage: "arrow.clockwise")
                    }
                    .buttonStyle(.link).disabled(!model.canRequest(.check))
                }
                VStack(spacing: 0) {
                    dragHint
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
            HStack {
                Button("Connection Settings…") { model.showConnection() }
                Spacer()
                if model.running && (model.needsRestart || !model.granted) {
                    Button("Restart Server…") { model.restart() }
                }
                Button(model.running && model.granted && !model.needsRestart ? "Done" : "Later") {
                    model.controller.setupWindowController?.close()
                }
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(.horizontal, 24).padding(.vertical, 20)
        .frame(width: 560)
        .background(Color(nsColor: .windowBackgroundColor))
    }
}
