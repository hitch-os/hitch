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
trap 'rm -f "$tmp"' EXIT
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

if [ $fail -eq 0 ]; then echo "firstboot tests: ok"; fi
exit $fail
