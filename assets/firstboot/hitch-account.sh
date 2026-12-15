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

main() {
    [[ -e $MARK ]] || exit 0
    # On a local virtual console with a framebuffer, launch the graphical setup screen.
    # Serial consoles (headless servers, CI) and systems without /dev/fb0 fall through to text.
    if [[ -x /usr/lib/hitch/hitch-setup && -c /dev/fb0 ]]; then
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
        break
    done

    log "creating user $user"
    if [[ -L /home ]]; then
        mkdir -p "$(readlink -f /home)" 2>/dev/null || true
    fi
    if ! useradd --create-home --shell /bin/bash ${name:+--comment "$name"} \
        --groups "$(account_groups)" "$user"; then
        # On OSTree / bootc systems, system groups live in /usr/lib/group (nss-altfiles)
        # so `useradd --groups` can fail; create the user first and seed /etc/group.
        if ! useradd --create-home --shell /bin/bash ${name:+--comment "$name"} "$user"; then
            printf '%s\n' "Could not create the account; it will be asked again at the next start."
            exit 1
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
    if ! printf '%s:%s\n' "$user" "$pass" | chpasswd; then
        # Some distros (e.g. openSUSE Leap 16.0) enforce strict PAM checks in
        # `chpasswd`; fall back to writing a SHA-512 hash directly via `usermod`.
        if command -v openssl >/dev/null 2>&1; then
            usermod --password "$(openssl passwd -6 "$pass")" "$user"
        fi
    fi
    unset pass again
    rm -f "$MARK"
    log "created user $user"
    printf '\n%s\n' "Created the account $user. Starting the desktop..."
    sleep 2
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    main "$@"
fi
