import AppKit

// A one-time welcome on the controller's first launch. The controller is a
// menu-bar app with no window and no Dock icon (LSUIElement + .accessory), so a
// new user who opens it sees nothing happen unless they spot the small icon
// near the clock, which a full menu bar or a MacBook's notch can also hide.
// (Reported in #236.)

enum FirstLaunch {
    /// UserDefaults key recording that the welcome was shown (or wasn't needed).
    static let shownKey = "didShowFirstLaunchWelcome"

    /// Show the welcome only if it was never shown and the server isn't set up
    /// yet. Someone upgrading, whose LaunchAgent is already installed, already
    /// knows where the controller lives.
    static func shouldShow(alreadyShown: Bool, agentInstalled: Bool) -> Bool {
        !alreadyShown && !agentInstalled
    }
}

extension AppController {
    /// Runs once, after the status item exists (so "Show Menu" can open it).
    func showFirstLaunchWelcomeIfNeeded() {
        let defaults = UserDefaults.standard
        let installed = agentState().loaded
        let show = FirstLaunch.shouldShow(
            alreadyShown: defaults.bool(forKey: FirstLaunch.shownKey),
            agentInstalled: installed
        )
        // Recorded before the alert, and also when the agent is already
        // installed, so the welcome never comes back.
        if show || installed {
            defaults.set(true, forKey: FirstLaunch.shownKey)
        }
        guard show else { return }

        let a = NSAlert()
        a.alertStyle = .informational
        a.messageText = L("macrdp Controller runs in the menu bar")
        a.informativeText = L("Click the display icon near the clock and choose “%@” to install and start the RDP server.\n\nIf the menu bar is full, the icon may be hidden behind the notch on a MacBook.",
                              L("Start (first run sets up)"))
        a.addButton(withTitle: L("Start Now"))
        a.addButton(withTitle: L("Show Menu"))
        a.addButton(withTitle: L("Close"))
        NSApp.activate(ignoringOtherApps: true)
        switch a.runModal() {
        case .alertFirstButtonReturn:
            start()
        case .alertSecondButtonReturn:
            statusItem.button?.performClick(nil)
        default:
            break
        }
    }
}
