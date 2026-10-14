#!/bin/bash
# Undo install-multiuser.sh: stop the broker and the per-session agents, remove
# their plists, and put every single-user LaunchAgent back and start it.
# Requires sudo. Env overrides: PRODUCT (Viga), BUNDLE_PREFIX (ca.nazmi).
set -uo pipefail
PRODUCT="${PRODUCT:-Viga}"
BUNDLE_PREFIX="${BUNDLE_PREFIX:-ca.nazmi}"
LABEL="${LABEL:-$BUNDLE_PREFIX.portico}"
[ "$(id -u)" = 0 ] || { echo "run with sudo" >&2; exit 1; }

launchctl bootout system "/Library/LaunchDaemons/$LABEL.broker.plist" 2>/dev/null || true
rm -f "/Library/LaunchDaemons/$LABEL.broker.plist"
for uid in $(launchctl list 2>/dev/null >/dev/null; who | awk '/console/{print $1}' | sort -u | while read u; do id -u "$u" 2>/dev/null; done); do
    launchctl bootout "gui/$uid/$LABEL.agent" 2>/dev/null || true
done
rm -f "/Library/LaunchAgents/$LABEL.agent.plist"
echo "==> broker and session agents removed"

for saved in /Users/*/Library/LaunchAgents/"$LABEL.plist.disabled-by-multiuser"; do
    [ -f "$saved" ] || continue
    plist="${saved%.disabled-by-multiuser}"
    mv "$saved" "$plist"
    owner="$(stat -f %Su "$plist")"; ouid="$(id -u "$owner")"
    launchctl bootstrap "gui/$ouid" "$plist" 2>/dev/null \
        && echo "==> restored and started $plist" || echo "==> restored $plist (start it at next login)"
done
echo "Policy files in /Library/Application Support/$PRODUCT were left in place."
