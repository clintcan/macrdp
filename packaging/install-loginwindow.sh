#!/bin/bash
# Install macrdp's login-window mode: RDP to the macOS login window after a
# log out or a reboot, so you can sign in remotely. Run with sudo:
#
#   sudo packaging/install-loginwindow.sh /path/to/macrdp /path/to/macrdp-vhid [user-macrdp-folder]
#
#   /path/to/macrdp       a built macrdp binary (target/release/macrdp, or
#                         /Applications/macrdp.app/Contents/MacOS/macrdp)
#   /path/to/macrdp-vhid  the virtual HID helper (packaging/macrdp-vhid/build.sh)
#   user-macrdp-folder    your own macrdp folder, usually
#                         ~/Library/Application Support/macrdp. Its cert.pem and
#                         key.pem are copied so clients see the same certificate
#                         before and after login, and the port is taken from
#                         its config.env.
#
# Karabiner-DriverKit-VirtualHIDDevice must already be installed and its driver
# approved (docs/login-window.md). Asks for the RDP username and password that
# clients use at the login window. Nothing runs until the next login window.
#
# Env overrides:
#   BUNDLE_PREFIX=com.clintcan   # job labels: $BUNDLE_PREFIX.macrdp.loginwindow
#                                # and $BUNDLE_PREFIX.macrdp.vhid-daemon
#   CODESIGN_IDENTITY=...        # default: macrdp-dev if the keychain has it, else ad hoc
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PKG_DIR="$REPO_ROOT/packaging"
BUNDLE_PREFIX="${BUNDLE_PREFIX:-com.clintcan}"
LABEL="$BUNDLE_PREFIX.macrdp.loginwindow"
VHID_DAEMON_LABEL="$BUNDLE_PREFIX.macrdp.vhid-daemon"
HELPERS=/Library/PrivilegedHelperTools
DEST="$HELPERS/macrdp-loginwindow"
VHID_DEST="$HELPERS/macrdp-vhid"
SETTINGS="/Library/Application Support/macrdp"
LOGS=/Library/Logs/macrdp
AGENT_PLIST="/Library/LaunchAgents/$LABEL.plist"
DAEMON_PLIST="/Library/LaunchDaemons/$VHID_DAEMON_LABEL.plist"
KARABINER_DAEMON="/Library/Application Support/org.pqrs/Karabiner-DriverKit-VirtualHIDDevice/Applications/Karabiner-VirtualHIDDevice-Daemon.app/Contents/MacOS/Karabiner-VirtualHIDDevice-Daemon"

USAGE="usage: sudo $0 /path/to/macrdp /path/to/macrdp-vhid [user-macrdp-folder]"
[ "$(id -u)" -eq 0 ] || { echo "run with sudo" >&2; echo "$USAGE" >&2; exit 1; }
BIN="${1:-}"
VHID="${2:-}"
USER_DIR="${3:-}"
if [ ! -f "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "$USAGE" >&2; exit 1
fi
if [ ! -f "$VHID" ] || [ ! -x "$VHID" ]; then
    echo "${VHID:-<missing>} is not a built macrdp-vhid (run packaging/macrdp-vhid/build.sh)" >&2
    echo "$USAGE" >&2; exit 1
fi
if [ -n "$USER_DIR" ] && { [ ! -f "$USER_DIR/cert.pem" ] || [ ! -f "$USER_DIR/key.pem" ]; }; then
    echo "$USER_DIR has no cert.pem and key.pem" >&2; exit 1
fi
# Every path this script writes as root must be a real file or folder, never
# a symlink that would send the write somewhere else.
for TARGET in "$DEST" "$VHID_DEST" "$DAEMON_PLIST" "$SETTINGS" \
    "$SETTINGS/loginwindow.env" "$SETTINGS/loginwindow.cred" "$SETTINGS/cert.pem" \
    "$SETTINGS/key.pem" "$LOGS" "$AGENT_PLIST"; do
    if [ -L "$TARGET" ]; then
        echo "$TARGET is a symlink; remove it and run this installer again" >&2
        exit 1
    fi
done

# Signing: a copy taken out of an app bundle no longer matches the bundle's
# signature, so both binaries are always signed again here. With a real
# certificate (macrdp-dev, see packaging/README.md) the Screen Recording grant
# survives reinstalls; an ad hoc signature has to be granted again every time.
if [ -z "${CODESIGN_IDENTITY:-}" ]; then
    # Output first, then match: grep -q in a pipe can stop the command with
    # SIGPIPE, which pipefail would count as a failure.
    IDENTITIES="$(security find-identity -v -p codesigning 2>/dev/null || true)"
    if grep -q '"macrdp-dev"' <<<"$IDENTITIES"; then
        CODESIGN_IDENTITY=macrdp-dev
    else
        CODESIGN_IDENTITY=-
    fi
fi

# 1. The two binaries, root-owned.
[ -d "$HELPERS" ] || install -d -o root -g wheel -m 755 "$HELPERS"
install -o root -g wheel -m 755 "$BIN" "$DEST"
codesign -s "$CODESIGN_IDENTITY" --force --identifier "$LABEL" "$DEST"
install -o root -g wheel -m 755 "$VHID" "$VHID_DEST"
codesign -s "$CODESIGN_IDENTITY" --force --identifier "$BUNDLE_PREFIX.macrdp.vhid" "$VHID_DEST"
if [ "$CODESIGN_IDENTITY" = "-" ]; then
    echo "==> installed $DEST and $VHID_DEST (signed ad hoc)"
else
    echo "==> installed $DEST and $VHID_DEST (signed with $CODESIGN_IDENTITY)"
fi

# 2. The LaunchDaemon that keeps the Karabiner virtual HID daemon running.
#    A loaded job whose plist changed is reloaded (kickstart would restart it
#    from launchd's cached copy).
DAEMON_CHANGED=1
NEW_DAEMON_PLIST="$(mktemp -t macrdp-vhid-daemon)"
trap 'rm -f "$NEW_DAEMON_PLIST"' EXIT
sed -e "s#__LABEL__#$VHID_DAEMON_LABEL#g" -e "s#__DAEMON__#$KARABINER_DAEMON#g" \
    "$PKG_DIR/vhid-daemon.plist.template" > "$NEW_DAEMON_PLIST"
if [ -f "$DAEMON_PLIST" ] && cmp -s "$NEW_DAEMON_PLIST" "$DAEMON_PLIST"; then
    DAEMON_CHANGED=0
fi
install -o root -g wheel -m 644 "$NEW_DAEMON_PLIST" "$DAEMON_PLIST"
rm -f "$NEW_DAEMON_PLIST"
trap - EXIT
if [ ! -x "$KARABINER_DAEMON" ]; then
    # Installed but not loaded: it loads at the next boot, or when this
    # installer runs again once the driver package is in.
    echo "Warning: Karabiner-DriverKit-VirtualHIDDevice isn't installed (no $KARABINER_DAEMON)." >&2
    echo "Wrote $DAEMON_PLIST without starting it. Install the driver package, approve" >&2
    echo "its driver, then run this installer again; until then keyboard and mouse are dropped." >&2
elif launchctl print "system/$VHID_DAEMON_LABEL" >/dev/null 2>&1; then
    if [ "$DAEMON_CHANGED" -eq 0 ]; then
        launchctl kickstart -k "system/$VHID_DAEMON_LABEL"
        echo "==> restarted $VHID_DAEMON_LABEL"
    else
        launchctl bootout "system/$VHID_DAEMON_LABEL" || true
        # bootout returns before the job is gone; bootstrap fails until it is.
        for _ in 1 2 3 4 5 6 7 8 9 10; do
            launchctl print "system/$VHID_DAEMON_LABEL" >/dev/null 2>&1 || break
            sleep 0.5
        done
        launchctl bootstrap system "$DAEMON_PLIST"
        echo "==> reloaded $VHID_DAEMON_LABEL with the new $DAEMON_PLIST"
    fi
else
    launchctl bootstrap system "$DAEMON_PLIST"
    echo "==> started $VHID_DAEMON_LABEL"
fi

# 3. Settings folder (root, 755), cert pair and loginwindow.env.
install -d -o root -g wheel -m 755 "$SETTINGS"
chmod -N "$SETTINGS" 2>/dev/null || true
if [ -n "$USER_DIR" ]; then
    install -o root -g wheel -m 644 "$USER_DIR/cert.pem" "$SETTINGS/cert.pem"
    install -o root -g wheel -m 600 "$USER_DIR/key.pem" "$SETTINGS/key.pem"
    chmod -N "$SETTINGS/key.pem" 2>/dev/null || true
    echo "==> copied cert.pem and key.pem from $USER_DIR"
fi

# The value of the last active BIND line in a config file: no "export", no
# inline comment, no quotes, spaces or carriage return.
bind_of() {
    sed -n -E 's/^[[:space:]]*(export[[:space:]]+)?BIND=//p' "$1" | tail -n 1 \
        | sed -E 's/[[:space:]]+#.*$//; s/^#.*$//' | tr -d "\"' \r\t"
}
# The port of a bind value, if it is a number from 1 to 65535.
port_of() {
    local port="${1##*:}"
    [[ "$port" =~ ^[0-9]{1,5}$ ]] && [ "$port" -ge 1 ] && [ "$port" -le 65535 ] \
        && echo "$port"
}
USER_BIND=""
if [ -n "$USER_DIR" ] && [ -f "$USER_DIR/config.env" ]; then
    USER_BIND="$(bind_of "$USER_DIR/config.env")"
fi
ENV_FILE="$SETTINGS/loginwindow.env"
if [ ! -e "$ENV_FILE" ]; then
    # The login-window agent always binds the wildcard address. The port must
    # match your own macrdp's, so the client reconnects to it after login.
    # Without a usable BIND it is 3390, the port of your own macrdp's
    # default (127.0.0.1:3390). The address family follows your BIND: an
    # IPv6 one ([...]:port) gets the IPv6 wildcard.
    PORT="$(port_of "$USER_BIND" || true)"
    WILDCARD=0.0.0.0
    if [[ "$USER_BIND" == \[* ]]; then
        WILDCARD="[::]"
    fi
    if [ -n "$PORT" ]; then
        echo "==> using port $PORT from $USER_DIR/config.env"
    else
        if [ -n "$USER_BIND" ]; then
            echo "Warning: BIND=$USER_BIND in $USER_DIR/config.env has no valid port; using 3390." >&2
        fi
        PORT=3390
    fi
    cat > "$ENV_FILE" <<ENV
# Settings for macrdp's login-window mode; same keys as config.env.
# Only display, cursor and input settings take effect in this mode.
# BIND: the port must match your own macrdp's BIND. Use the wildcard address
# ($WILDCARD) here and in your config.env.
BIND=$WILDCARD:$PORT
# Video: H.264 (1) or bitmaps only (0, no GPU encode).
#ENABLE_H264=1
# Blank recovery needs the link RTT, which this mode doesn't measure.
BLANK_RECOVERY=0
ENV
    echo "==> wrote $ENV_FILE"
else
    echo "==> keeping existing $ENV_FILE"
fi
# New or kept: root's, 644, no ACL (an older hand setup may have left it
# otherwise).
chown root:wheel "$ENV_FILE"
chmod 644 "$ENV_FILE"
chmod -N "$ENV_FILE" 2>/dev/null || true
if grep -Eq '^[[:space:]]*(export[[:space:]]+)?VHID_HELPER=' "$ENV_FILE"; then
    echo "Note: VHID_HELPER in $ENV_FILE is no longer a setting and is ignored;"
    echo "login-window mode always runs $VHID_DEST."
fi
# The port in effect: the last active BIND in loginwindow.env. Without one
# the server uses 3389.
LW_BIND="$(bind_of "$ENV_FILE")"
LW_PORT="$(port_of "$LW_BIND" || true)"
[ -n "$LW_PORT" ] || LW_PORT=3389
LW_WILDCARD=0.0.0.0
if [[ "$LW_BIND" == \[* ]]; then
    LW_WILDCARD="[::]"
fi

# 4. The RDP login for the login window. NLA checks clients against it. It is
#    not your Mac password, though you may choose the same one.
IFS= read -r -p "RDP username for the login window (not your Mac account): " RDP_USER
# The server trims the username, so one of only spaces is empty.
[[ "$RDP_USER" =~ [^[:space:]] ]] || { echo "the username is empty" >&2; exit 1; }
IFS= read -r -s -p "RDP password: " RDP_PW; echo
IFS= read -r -s -p "RDP password again: " RDP_PW2; echo
[ -n "$RDP_PW" ] || { echo "the password is empty" >&2; exit 1; }
[ "$RDP_PW" = "$RDP_PW2" ] || { unset RDP_PW RDP_PW2; echo "the passwords don't match" >&2; exit 1; }
TMP="$(mktemp "$SETTINGS/.loginwindow.cred.XXXXXX")"
trap 'rm -f "$TMP"' EXIT
chown root:wheel "$TMP"
chmod 600 "$TMP"
# printf is a shell builtin, so the password never shows up in `ps`.
printf '%s\n%s\n' "$RDP_USER" "$RDP_PW" > "$TMP"
unset RDP_PW RDP_PW2
chmod -N "$TMP" 2>/dev/null || true
mv -f "$TMP" "$SETTINGS/loginwindow.cred"
trap - EXIT
echo "==> wrote $SETTINGS/loginwindow.cred (root, 600)"

# 5. Logs folder and the LaunchAgent. launchd loads it at the next login
#    window; there is nothing to bootstrap from a logged-in session.
install -d -o root -g wheel -m 755 "$LOGS"
sed -e "s#__LABEL__#$LABEL#g" -e "s#__BIN__#$DEST#g" \
    -e "s#__DAEMON_LABEL__#$VHID_DAEMON_LABEL#g" \
    "$PKG_DIR/loginwindow.plist.template" > "$AGENT_PLIST"
chown root:wheel "$AGENT_PLIST"
chmod 644 "$AGENT_PLIST"
echo "==> wrote $AGENT_PLIST"

echo
echo "Installed. Before you log out:"
echo "  1. Give the login-window binary Screen Recording (macOS never prompts a root process):"
echo "     System Settings > Privacy & Security > Screen Recording, click +,"
echo "     press Cmd+Shift+G, enter $DEST, choose Open, switch it on."
if [ "$CODESIGN_IDENTITY" = "-" ]; then
    echo "     It is signed ad hoc, so do this again after every reinstall"
    echo "     (a code-signing certificate keeps the grant; see packaging/README.md)."
fi
echo "  2. At the first connect, macOS asks whether macrdp-loginwindow may bypass the"
echo "     system private window picker. Click Allow (you can click it through RDP)."
case "$USER_BIND" in
    ""|127.*|localhost:*|"[::1]":*)
        # The login window listens on every interface; a loopback-only (or
        # default) user BIND can't take those clients over after login.
        echo "  !  Your own macrdp listens on loopback only (BIND=${USER_BIND:-127.0.0.1:3390, the default})."
        echo "     The login window listens on every interface, so remote clients reach it but"
        echo "     not your own macrdp after login. Set BIND=$LW_WILDCARD:$LW_PORT in its config.env."
        ;;
    "0.0.0.0:$LW_PORT"|"[::]:$LW_PORT") ;;
    *)
        echo "  !  Your config.env has BIND=$USER_BIND. Set BIND=$LW_WILDCARD:$LW_PORT there, or the"
        echo "     client can't reconnect to your own macrdp after login."
        ;;
esac
echo "  3. Log out, or reboot (FileVault must be off for a reboot to reach the login window)."
if grep -q 'FileVault is On' <<<"$(fdesetup status 2>/dev/null || true)"; then
    echo "     FileVault is on: after a reboot only a log out reaches the login window."
fi
echo "     Connect an RDP client to port $LW_PORT of this Mac with the RDP login above,"
echo "     then sign in at the Mac login window. The session then resets and the client"
echo "     reconnects to your own macrdp on the same port."
echo
echo "Log:       sudo cat $LOGS/loginwindow.log"
echo "Uninstall: sudo packaging/uninstall-loginwindow.sh"

# Without the Karabiner daemon the pointer still moves (warps don't need it)
# but typing and clicks can't work, so say so loudly.
if [ -x "$KARABINER_DAEMON" ]; then
    DAEMON_RUNNING=0
    for _ in 1 2 3 4 5; do
        # Output first, then match: grep -q in a pipe can stop launchctl with
        # SIGPIPE, which pipefail would count as a failure.
        DAEMON_PRINT="$(launchctl print "system/$VHID_DAEMON_LABEL" 2>/dev/null || true)"
        if grep -Eq '^[[:space:]]*state = running' <<<"$DAEMON_PRINT"; then
            DAEMON_RUNNING=1
            break
        fi
        sleep 1
    done
    if [ "$DAEMON_RUNNING" -eq 1 ]; then
        echo "The Karabiner daemon job ($VHID_DAEMON_LABEL) is running."
    else
        echo >&2
        echo "WARNING: the Karabiner daemon job $VHID_DAEMON_LABEL is not running." >&2
        echo "Login-window typing and clicks will not work until it is. Check it with:" >&2
        echo "  sudo launchctl print system/$VHID_DAEMON_LABEL | grep state" >&2
        echo "If it is loaded, restart it with:" >&2
        echo "  sudo launchctl kickstart -k system/$VHID_DAEMON_LABEL" >&2
        echo "If it isn't loaded, load it with:" >&2
        echo "  sudo launchctl bootstrap system $DAEMON_PLIST" >&2
    fi
fi
