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
printf 'PARTLABEL=hitch-root\t/\text4\terrors=remount-ro\t0\t1\nPARTLABEL=hitch-esp\t/boot/efi\tvfat\tumask=0077,nofail\t0\t1\nPARTLABEL=hitch-rootfs\t/srv\text4\tdefaults\t0\t2\n' > "$fstab"
check_not rewrite_fstab "$fstab" "$root_uuid" ""
check grep -q '^PARTLABEL=hitch-root	/' "$fstab"
check rewrite_fstab "$fstab" "$root_uuid" "$esp_uuid"
check grep -q "^PARTUUID=$root_uuid	/	ext4" "$fstab"
check grep -q "^PARTUUID=$esp_uuid	/boot/efi	vfat" "$fstab"
check grep -q '^PARTLABEL=hitch-rootfs	/srv' "$fstab"

if [ $fail -eq 0 ]; then echo "firstboot tests: ok"; fi
exit $fail
