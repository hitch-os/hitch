#!/bin/bash
# shellcheck disable=SC2016  # the $ signs in hashes are meant literally
# Unit tests for hitch-firstboot's config parsing and validation (no root needed).
set -u
here=$(cd "$(dirname "$0")" && pwd)
LOG=/dev/null
# shellcheck source-path=SCRIPTDIR source=hitch-firstboot.sh
source "$here/hitch-firstboot.sh"
LOG=/dev/null

fail=0
check() { if "$@"; then :; else echo "FAIL: $*"; fail=1; fi; }
check_not() { if "$@"; then echo "FAIL (expected false): $*"; fail=1; fi; }

tmp=$(mktemp)
fstab=$(mktemp)
trap 'rm -f "$tmp" "$fstab"' EXIT
printf '%s\r\n' \
    '# comment' \
    'hostname=lab-3' \
    'username=student' \
    'password_hash=$6$salt$abc/DEF.123' \
    'admin=yes' \
    'force_password_change=yes' \
    'full_name=Student Three' \
    'evil=$(rm -rf /)' > "$tmp"

read_conf "$tmp" 2>/dev/null
check [ "${CONF[hostname]}" = "lab-3" ]
check [ "${CONF[username]}" = "student" ]
check [ "${CONF[password_hash]}" = '$6$salt$abc/DEF.123' ]
check [ "${CONF[admin]}" = "yes" ]
check [ "${CONF[full_name]}" = "Student Three" ]
check [ -z "${CONF[evil]:-}" ]

check valid_username student
check valid_username _svc-1
check_not valid_username Student
check_not valid_username "bad name"
check_not valid_username "root;reboot"

check valid_hostname lab-3
check_not valid_hostname -lab
check_not valid_hostname "lab 3"

check valid_hash '$6$salt$hash'
check valid_hash '$y$j9T$salt$hash'
check_not valid_hash 'plaintext'
check_not valid_hash '$6$a:b'

check valid_full_name "Student Three"
check_not valid_full_name "a:b"

root_uuid=0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0
esp_uuid=11111111-2222-3333-4444-555555555555
check valid_partuuid "$root_uuid"
check_not valid_partuuid "not-a-uuid"
printf 'PARTLABEL=hitch-root\t/\text4\terrors=remount-ro\t0\t1\nPARTLABEL=hitch-esp\t/boot/efi\tvfat\tumask=0077,nofail,noauto\t0\t0\nPARTLABEL=hitch-rootfs\t/srv\text4\tdefaults\t0\t2\n' > "$fstab"
check_not rewrite_fstab "$fstab" "$root_uuid" ""
check grep -q '^PARTLABEL=hitch-root	/' "$fstab"
check rewrite_fstab "$fstab" "$root_uuid" "$esp_uuid"
check grep -q "^PARTUUID=$root_uuid	/	ext4" "$fstab"
check grep -q "^PARTUUID=$esp_uuid	/boot/efi	vfat	umask=0077,nofail	0	1\$" "$fstab"
check_not grep -q noauto "$fstab"
check grep -q '^PARTLABEL=hitch-rootfs	/srv' "$fstab"

# Several systems on one drive: each takes the hitch-esp nearest before its own root.
SYS_BLOCK=$(mktemp -d)
for n in 1 2 3 4 5; do mkdir -p "$SYS_BLOCK/sdx$n" && echo "$n" >"$SYS_BLOCK/sdx$n/partition"; done
lsblk() {
    printf '%s\n' "/dev/sdx1 hitch-menu" "/dev/sdx2 hitch-esp" "/dev/sdx3 hitch-root" \
        "/dev/sdx4 hitch-esp" "/dev/sdx5 hitch-root"
}
check [ "$(own_part hitch-esp /dev/sdx /dev/sdx3)" = /dev/sdx2 ]
check [ "$(own_part hitch-esp /dev/sdx /dev/sdx5)" = /dev/sdx4 ]
check [ "$(own_part hitch-esp /dev/sdx /dev/sdx1)" = /dev/sdx2 ]
check [ -z "$(own_part hitch-recovery /dev/sdx /dev/sdx5)" ]
unset -f lsblk
rm -rf "$SYS_BLOCK"
unset SYS_BLOCK

# Time zones: a known name is linked, anything else is left alone.
tzroot=$(mktemp -d)
mkdir -p "$tzroot/zi/Asia" "$tzroot/etc"
: >"$tzroot/zi/Asia/Dhaka"
ZONEINFO=$tzroot/zi
unset CONF; declare -A CONF=([timezone]=Asia/Dhaka)
set_timezone "$tzroot" 2>/dev/null
check [ "$(cat "$tzroot/etc/timezone")" = "Asia/Dhaka" ]
check [ -e "$tzroot/etc/localtime" ]  # (a copy, not a link, under Git Bash)
rm -f "$tzroot/etc/timezone" "$tzroot/etc/localtime"
for bad in '../../etc/shadow' 'Europe/Nowhere' 'Asia/Dhaka;reboot'; do
    unset CONF; declare -A CONF=([timezone]=$bad)
    set_timezone "$tzroot" 2>/dev/null
    check_not [ -e "$tzroot/etc/timezone" ]
done
rm -rf "$tzroot"

# The SecureBoot EFI variable: 4 attribute bytes, then the state.
sb=$(mktemp)
printf '\x06\x00\x00\x00\x01' >"$sb"
check secure_boot_on "$sb"
printf '\x06\x00\x00\x00\x00' >"$sb"
check_not secure_boot_on "$sb"
rm -f "$sb"

# account=ask without a username leaves the mark for hitch-account; with one, it does not.
ask_dir=$(mktemp -d)
ASK_MARK=$ask_dir/ask-account
unset CONF; declare -A CONF=([account]=ask)
skip_setup_wizards() { :; }
create_user 2>/dev/null
check [ -e "$ASK_MARK" ]
rm -f "$ASK_MARK"
unset CONF; declare -A CONF=()
create_user 2>/dev/null
check_not [ -e "$ASK_MARK" ]

# hitch-account: the questions, with typing mistakes on the way. useradd and chpasswd are
# stand-ins that record what they were given.
(
    # shellcheck source-path=SCRIPTDIR source=hitch-account.sh
    source "$here/hitch-account.sh"
    MARK=$ask_dir/ask-account
    PENDING=$ask_dir/account-pending
    LOG=/dev/null
    : >"$MARK"
    # A restart had cut an earlier try short: its half-made account "grace" goes first.
    printf 'grace\n' >"$PENDING"
    userdel() { printf '%s\n' "$*" >"$ask_dir/userdel"; }
    id() { [[ $1 == root || ($1 == grace && ! -e $ask_dir/userdel) ]]; }
    getent() { [[ $2 == sudo || $2 == adm ]]; }
    useradd() { printf '%s\n' "$*" >"$ask_dir/useradd"; }
    chpasswd() { cat >"$ask_dir/chpasswd"; }
    sleep() { :; }
    # Bad name, bad username, taken username, empty password, mismatch, then right.
    printf '%s\n' 'A:B' 'Ada Lovelace' 'Ada!' 'Ada Lovelace' 'root' \
        'Ada Lovelace' '' '' 'Ada Lovelace' '' 'one' 'two' 'Ada Lovelace' '' 'secret' 'secret' |
        main >"$ask_dir/screen"
)
check grep -q 'Created the account ada' "$ask_dir/screen"
check grep -qx -- '--create-home --shell /bin/bash --comment Ada Lovelace --groups sudo,adm ada' "$ask_dir/useradd"
check grep -qx 'ada:secret' "$ask_dir/chpasswd"
check_not [ -e "$ask_dir/ask-account" ]
check_not grep -q secret "$ask_dir/screen"
check grep -qx -- '--remove grace' "$ask_dir/userdel"
check_not [ -e "$ask_dir/account-pending" ]
check [ "$(bash -c "source '$here/hitch-account.sh'; suggest_username 'Élodie 3'")" = "lodie" ]
rm -rf "$ask_dir"

# The system's language must not change what a valid name is (Turkish: i, ı, İ).
if locale -a 2>/dev/null | grep -qi '^tr_TR\.utf'; then
    check bash -c "export LC_ALL=tr_TR.UTF-8; source '$here/hitch-firstboot.sh'; valid_hostname hitch-ci && valid_username ci"
    check bash -c "export LC_ALL=tr_TR.UTF-8; source '$here/hitch-account.sh'; valid_username ci"
fi

if [ $fail -eq 0 ]; then echo "firstboot tests: ok"; fi
exit $fail
