#!/bin/bash
# hitch-account: asks for the first account on the screen, before the login screen, for
# systems whose own first start cannot create one (Kubuntu, Mint, Zorin, Pop!_OS, ...).
# hitch-firstboot leaves /var/lib/hitch/ask-account when firstboot.conf says `account=ask`;
# hitch-account.service runs this on tty1 while that file exists.
#
# The password is typed here and handed straight to chpasswd (which hashes it); it is never
# written anywhere in plain text.

set -uo pipefail
# ASCII ranges in the checks below (see hitch-firstboot: Turkish i/ı broke them otherwise).
export LC_ALL=C

MARK=/var/lib/hitch/ask-account
# The username being created, kept until its password is set: a restart or power cut half way
# leaves it, and the next start removes that unfinished account before asking again.
PENDING=/var/lib/hitch/account-pending
LOG=/var/log/hitch-firstboot.log

log() { printf '%s hitch-account: %s\n' "$(date -Is)" "$*" >>"$LOG"; }

valid_username() { [[ $1 =~ ^[a-z_][a-z0-9_-]{0,31}$ ]]; }
valid_full_name() { [[ $1 != *[:,]* ]]; }

# "Ada Lovelace" -> "ada"
suggest_username() {
    local first=${1%% *}
    first=$(printf '%s' "${first,,}" | tr -cd 'a-z0-9_-')
    [[ $first =~ ^[a-z_] ]] || first=user
    printf '%s' "${first:0:32}"
}

# Groups an installer gives the first account, where the system has them.
account_groups() {
    local g out=()
    for g in sudo wheel adm cdrom dip plugdev lpadmin sambashare; do
        getent group "$g" >/dev/null && out+=("$g")
    done
    (IFS=,; printf '%s' "${out[*]}")
}

# Read one line into the caller's variable named $1 after printing prompt $2; fails at end
# of input.
ask() {
    printf '%s' "$2"
    IFS= read -r "$1"
}

ask_secret() {
    printf '%s' "$2"
    IFS= read -rs "$1"
    local rc=$?
    printf '\n'
    return $rc
}

# Remove the account an earlier, unfinished try made (named in $PENDING), so the same username
# can be picked again.
undo_pending() {
    [[ -f $PENDING ]] || return 0
    local u=
    IFS= read -r u <"$PENDING" || true
    if valid_username "$u" && id "$u" >/dev/null 2>&1; then
        log "removing the unfinished account $u"
        userdel --remove "$u" 2>/dev/null || userdel "$u" 2>/dev/null || true
    fi
    rm -f "$PENDING"
    sync
}

# Make the account; the password is set or the account is removed again.
create_account() {
    local user=$1 name=$2 pass=$3
    printf '%s\n' "$user" >"$PENDING"
    sync
    log "creating user $user"
    if [[ -L /home ]]; then
        mkdir -p "$(readlink -f /home)" 2>/dev/null || true
    fi
    if ! useradd --create-home --shell /bin/bash ${name:+--comment "$name"} \
        --groups "$(account_groups)" "$user"; then
        # On OSTree / bootc systems, system groups live in /usr/lib/group (nss-altfiles)
        # so `useradd --groups` can fail; create the user first and seed /etc/group.
        if ! useradd --create-home --shell /bin/bash ${name:+--comment "$name"} "$user"; then
            undo_pending
            return 1
        fi
        local g
        for g in sudo wheel adm cdrom dip plugdev lpadmin sambashare; do
            if getent group "$g" >/dev/null 2>&1; then
                if [[ -f /etc/group ]] && ! grep -q "^${g}:" /etc/group; then
                    getent group "$g" >> /etc/group 2>/dev/null || true
                fi
                usermod -aG "$g" "$user" 2>/dev/null || true
            fi
        done
    fi
    local set=no
    if printf '%s:%s\n' "$user" "$pass" | chpasswd; then
        set=yes
    # Some distros (e.g. openSUSE Leap 16.0) enforce strict PAM checks in `chpasswd`; fall
    # back to writing a SHA-512 hash directly via `usermod`.
    elif command -v openssl >/dev/null 2>&1 &&
        usermod --password "$(openssl passwd -6 "$pass")" "$user"; then
        set=yes
    fi
    if [[ $set != yes ]]; then
        log "could not set the password for $user"
        undo_pending
        return 1
    fi
    # Done: the mark goes first, then the note, so a restart in between finds no mark and
    # leaves the finished account alone.
    rm -f "$MARK"
    sync
    rm -f "$PENDING"
    sync
}

main() {
    [[ -e $MARK ]] || exit 0
    undo_pending
    # On a local virtual console with a screen (/dev/fb0, or DRM where the kernel has no fb0,
    # as on Fedora 44), launch the graphical setup screen. Serial consoles (headless servers,
    # CI) and systems with no screen fall through to text.
    if [[ -x /usr/lib/hitch/hitch-setup ]] && { [[ -c /dev/fb0 ]] || compgen -G '/dev/dri/card*' >/dev/null; }; then
        case "$(tty 2>/dev/null || true)" in
            /dev/tty[0-9]*)
                if /usr/lib/hitch/hitch-setup; then
                    exit 0
                fi
                log "graphical setup unavailable; falling back to text prompt"
                ;;
        esac
    fi
    local name user suggestion pass again
    printf '\033[2J\033[H'
    printf '%s\n\n' "Welcome. Create the account you will log in with."
    while :; do
        ask name "Your name: " || exit 1
        if ! valid_full_name "$name"; then
            printf '%s\n' "Please leave out ':' and ','."
            continue
        fi
        suggestion=$(suggest_username "$name")
        ask user "Username [$suggestion]: " || exit 1
        user=${user:-$suggestion}
        if ! valid_username "$user"; then
            printf '%s\n' "Use lowercase letters, digits, '-' or '_', starting with a letter."
            continue
        fi
        if id "$user" >/dev/null 2>&1; then
            printf '%s\n' "$user is taken by the system; pick another username."
            continue
        fi
        ask_secret pass "Password: " || exit 1
        if [[ -z $pass ]]; then
            printf '%s\n' "The password cannot be empty."
            continue
        fi
        ask_secret again "Password again: " || exit 1
        if [[ $pass != "$again" ]]; then
            printf '%s\n\n' "The passwords differ; let's try again."
            continue
        fi
        if ! create_account "$user" "$name" "$pass"; then
            printf '%s\n\n' "Could not create the account; let's try again."
            continue
        fi
        break
    done
    unset pass again
    log "created user $user"
    printf '\n%s\n' "Created the account $user. Starting the desktop..."
    sleep 2
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    main "$@"
fi
