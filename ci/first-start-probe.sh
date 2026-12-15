#!/usr/bin/env bash
# Boot test only (ci/boot-test.sh puts it in the test image): once the login screen is up,
# report on the serial console what the first start shows, so the test can tell whether the
# system offers to create the first account when Hitch created none.
set -u

say() { echo "hitch-ci: $*"; }

# Wait for the display manager and give the greeter or setup time to come up.
for ((i = 0; i < 180; i += 5)); do
    systemctl is-active --quiet display-manager.service && break
    sleep 5
done
say "display manager: $(systemctl show -p Id --value display-manager.service 2>/dev/null) ($(systemctl is-active display-manager.service 2>/dev/null))"
sleep 60

# People with accounts (uid 1000 and up, excluding nologin/noshell daemon users like NixOS's nixbld*).
users=$(getent passwd | awk -F: '$3 >= 1000 && $3 < 60000 && $7 !~ /(nologin|noshell|false)$/ { printf "%s ", $1 }')
say "accounts: ${users:-none}"
for u in $users; do say "password $(passwd -S "$u" 2>/dev/null)"; done

# A setup that makes the first account, if one is running.
pids=$(pgrep -d, -f 'gnome-initial-setup|cosmic-initial-setup|plasma-setup|kde-initial|oem-config|initial-setup')
setup=
[[ -n $pids ]] && setup=$(ps -o user:24,args --no-headers -p "$pids" | head -n 5)
if [[ -n $setup ]]; then
    while IFS= read -r line; do say "setup process: $line"; done <<<"$setup"
    say "first-account setup running"
else
    say "no first-account setup running"
fi
while IFS= read -r line; do say "session: $line"; done < <(loginctl list-sessions --no-legend 2>/dev/null)
if command -v efibootmgr >/dev/null; then
    say "efiboot: $(efibootmgr 2>/dev/null | tr '\n' ' ')"
fi
# What went wrong during this boot (a greeter that keeps restarting shows up here).
while IFS= read -r line; do say "journal: $line"; done < <(journalctl -b -p err --no-pager -o short-monotonic 2>/dev/null | tail -n 60)
while IFS= read -r line; do say "greeter: $line"; done < <(journalctl -b --no-pager -o cat _COMM=gnome-shell _COMM=gdm-session-wor _COMM=gdm-wayland-ses _COMM=gdm-x-session 2>/dev/null | grep -iE 'error|fail|crash|abort|segfault|cannot|unable' | tail -n 30)
say "probe done"
