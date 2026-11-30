#!/bin/bash
# Remove macrdp's login-window mode (everything install-loginwindow.sh put in
# place). Run with sudo:
#
#   sudo packaging/uninstall-loginwindow.sh           # keeps settings, RDP login, cert pair
#   sudo packaging/uninstall-loginwindow.sh --purge   # deletes those too
#
# The Karabiner-DriverKit-VirtualHIDDevice driver package stays installed;
# remove it with its own uninstaller if you no longer need it.
#
# Env overrides:
#   BUNDLE_PREFIX=com.clintcan   # must match the one used at install
set -euo pipefail

BUNDLE_PREFIX="${BUNDLE_PREFIX:-com.clintcan}"
LABEL="$BUNDLE_PREFIX.macrdp.loginwindow"
VHID_DAEMON_LABEL="$BUNDLE_PREFIX.macrdp.vhid-daemon"
DEST=/Library/PrivilegedHelperTools/macrdp-loginwindow
VHID_DEST=/Library/PrivilegedHelperTools/macrdp-vhid
SETTINGS="/Library/Application Support/macrdp"
LOGS=/Library/Logs/macrdp
AGENT_PLIST="/Library/LaunchAgents/$LABEL.plist"
DAEMON_PLIST="/Library/LaunchDaemons/$VHID_DAEMON_LABEL.plist"
# Process names are cut to 16 characters, so match the full command line (the
# binary path, then a space or the end) instead of pgrep -x.
SERVER_RE="^$DEST( |\$)"
VHID_RE="^$VHID_DEST( |\$)"

[ "$(id -u)" -eq 0 ] || { echo "run with sudo" >&2; exit 1; }
case "${1:-}" in
    ""|--purge) ;;
    *) echo "usage: sudo $0 [--purge]" >&2; exit 1 ;;
esac

# 1. The login-window agent. launchd loads it only into the LoginWindow
#    session and ends it when a user logs in, so from a logged-in session it
#    is normally not running at all. There is no documented launchctl domain
#    name for that session that works reliably across macOS releases, so
#    instead of a bootout: remove the plist first (launchd won't load it at
#    the next login window), then stop any copy still running (for example
#    when this runs over ssh while the Mac sits at the login window) by its
#    exact path, and delete the binary so a KeepAlive restart has nothing to
#    start. A job left loaded that way goes away with that session.
rm -f "$AGENT_PLIST"
pkill -f "$SERVER_RE" || true
sleep 1
if pgrep -f "$SERVER_RE" >/dev/null; then
    pkill -9 -f "$SERVER_RE" || true
    sleep 1
fi
if pgrep -f "$SERVER_RE" >/dev/null; then
    echo "$DEST is still running; not removing files. Check: pgrep -lf macrdp-loginwindow" >&2
    exit 1
fi
rm -f "$DEST"
echo "==> removed $AGENT_PLIST and $DEST"

# 2. The helper. With the server gone it sees EOF on stdin, releases every key
#    and button, and exits by itself; stop it only if it is still there.
if pgrep -f "$VHID_RE" >/dev/null; then
    sleep 1
    pkill -f "$VHID_RE" || true
fi
rm -f "$VHID_DEST"
echo "==> removed $VHID_DEST"

# 3. The LaunchDaemon that keeps the Karabiner daemon running. A system
#    domain job, so bootout by label works.
if launchctl print "system/$VHID_DAEMON_LABEL" >/dev/null 2>&1; then
    launchctl bootout "system/$VHID_DAEMON_LABEL" \
        || echo "launchctl bootout of $VHID_DAEMON_LABEL failed (status $?); see above" >&2
fi
rm -f "$DAEMON_PLIST"
echo "==> removed $DAEMON_PLIST"

# 4. Settings.
if [ "${1:-}" = "--purge" ]; then
    rm -f "$SETTINGS/loginwindow.cred" "$SETTINGS/loginwindow.env" \
        "$SETTINGS/cert.pem" "$SETTINGS/key.pem"
    rmdir "$SETTINGS" 2>/dev/null || true
    echo "==> removed the settings, RDP login and cert pair in $SETTINGS"
else
    echo "Kept $SETTINGS (settings, RDP login, cert pair); --purge deletes them."
fi
echo "Kept the logs in $LOGS (sudo rm -r $LOGS to delete them)."
echo "The Screen Recording entry for macrdp-loginwindow can be removed in"
echo "System Settings > Privacy & Security > Screen Recording (select it, click -)."
