#!/bin/bash
# hitch-firstboot: turns a freshly written Hitch drive into one person's own system.
# Runs once, as root, from hitch-firstboot.service, then disables itself.
#
# 1. New identity: machine-id, SSH host keys, hostname.
# 2. Pin fstab to this drive's own PARTUUIDs (the image names partitions by label).
# 3. Grow the root partition and filesystem to fill the drive.
# 4. Create the user account from the EFI partition's hitch/firstboot.conf, if any.
# 5. Delete the config (it holds a password hash) and disable this service.
#
# firstboot.conf is plain `key=value` lines (no shell evaluation):
#   hostname=lab-3
#   username=student
#   password_hash=$6$...        (crypt(3) hash, never a plain password)
#   admin=yes|no
#   force_password_change=yes|no
#   full_name=Student Three
#   timezone=Asia/Dhaka         (IANA name; must exist under /usr/share/zoneinfo)
#   account=ask                 (no account given: ask for it on screen before the login
#                                screen, via hitch-account.service)

set -uo pipefail
# The checks below use ranges like [a-z]; in some locales (Turkish: i, ı, İ) those do not
# mean ASCII letters, and 'hitch-ci' was refused as a hostname. Run in the C locale.
export LC_ALL=C

LOG=/var/log/hitch-firstboot.log
DONE_MARK=/var/lib/hitch/firstboot-done
ASK_MARK=${ASK_MARK:-/var/lib/hitch/ask-account}
CONF_CANDIDATES=(/boot/efi/hitch/firstboot.conf /efi/hitch/firstboot.conf /boot/hitch/firstboot.conf)

log() { printf '%s hitch-firstboot: %s\n' "$(date -Is)" "$*" | tee -a "$LOG" >&2; }

# --- config -----------------------------------------------------------------

declare -A CONF=()

# Read key=value lines into CONF. Values are taken literally (a hash contains `$`).
read_conf() {
    local file=$1 line key value
    while IFS= read -r line || [[ -n $line ]]; do
        line=${line%$'\r'}
        [[ -z $line || $line == \#* ]] && continue
        [[ $line == *=* ]] || continue
        key=${line%%=*}
        value=${line#*=}
        case $key in
            hostname|username|password_hash|admin|force_password_change|full_name|account|timezone|boot_label) CONF[$key]=$value ;;
            *) log "ignoring unknown key '$key'" ;;
        esac
    done < "$file"
}

valid_username() { [[ $1 =~ ^[a-z_][a-z0-9_-]{0,31}$ ]]; }
valid_hostname() { [[ $1 =~ ^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$ ]]; }
valid_hash() { [[ $1 =~ ^\$(6|5|y|2b)\$[^:[:space:]]+$ ]]; }
valid_full_name() { [[ $1 != *[:,$'\n']* ]]; }
valid_timezone() { [[ $1 =~ ^[A-Za-z0-9_+-]+(/[A-Za-z0-9_+-]+){0,2}$ ]]; }
valid_partuuid() { [[ $1 =~ ^[0-9A-Fa-f]{8}-([0-9A-Fa-f]{4}-){3}[0-9A-Fa-f]{12}$ ]]; }

# --- steps ------------------------------------------------------------------

new_identity() {
    if mountpoint -q /etc/machine-id 2>/dev/null; then
        # The image ships an empty machine-id, so systemd made a fresh one for this boot and
        # mounted it over the file. It is already this drive's own: keep it.
        log "keeping the machine-id systemd created for this drive"
        systemd-machine-id-setup --commit >/dev/null 2>&1 || true
    else
        log "creating a new machine-id"
        rm -f /etc/machine-id /var/lib/dbus/machine-id
        if command -v systemd-machine-id-setup >/dev/null; then
            systemd-machine-id-setup >/dev/null
        else
            tr -d '-' < /proc/sys/kernel/random/uuid > /etc/machine-id
        fi
    fi
    [[ -d /var/lib/dbus ]] && ln -sf /etc/machine-id /var/lib/dbus/machine-id

    if compgen -G '/etc/ssh/ssh_host_*' >/dev/null || [[ -d /etc/ssh ]]; then
        log "creating new SSH host keys"
        rm -f /etc/ssh/ssh_host_*
        command -v ssh-keygen >/dev/null && ssh-keygen -A >/dev/null
    fi
}

if [[ -z ${ZONEINFO:-} ]]; then
    if [[ -d /usr/share/zoneinfo ]]; then
        ZONEINFO=/usr/share/zoneinfo
    elif [[ -d /etc/zoneinfo ]]; then
        ZONEINFO=/etc/zoneinfo
    else
        ZONEINFO=/usr/share/zoneinfo
    fi
fi

# The time zone (systems without their own setup would otherwise stay on UTC).
set_timezone() {
    local tz=${CONF[timezone]:-} root=${1:-}
    [[ -z $tz ]] && return 0
    if ! valid_timezone "$tz" || [[ ! -f $ZONEINFO/$tz ]]; then
        log "unknown time zone '$tz', keeping the default"
        return 0
    fi
    log "time zone $tz"
    rm -f "$root/etc/localtime"
    ln -sf "$ZONEINFO/$tz" "$root/etc/localtime"
    [[ -L $root/etc/timezone ]] && rm -f "$root/etc/timezone"
    printf '%s\n' "$tz" >"$root/etc/timezone"
}

set_hostname() {
    local name=${CONF[hostname]:-}
    [[ -z $name ]] && return 0
    if ! valid_hostname "$name"; then
        log "invalid hostname '$name', keeping the default"
        return 0
    fi
    log "setting hostname to $name"
    if command -v hostnamectl >/dev/null && hostnamectl set-hostname "$name" 2>/dev/null; then
        :
    else
        [[ -L /etc/hostname ]] && rm -f /etc/hostname
        printf '%s\n' "$name" > /etc/hostname
        printf '%s\n' "$name" > /proc/sys/kernel/hostname 2>/dev/null || true
    fi
    if [[ -L /etc/hosts ]]; then
        cp --remove-destination "$(readlink -f /etc/hosts)" /etc/hosts
    fi
    if [[ -f /etc/hosts ]] && grep -q '^127\.0\.1\.1' /etc/hosts; then
        sed -i "s/^127\.0\.1\.1.*/127.0.1.1\t$name/" /etc/hosts
    else
        printf '127.0.1.1\t%s\n' "$name" >> /etc/hosts
    fi
}

# Point fstab's hitch-root, hitch-esp, and (optional) hitch-recovery label entries at the given PARTUUIDs.
# The image's /boot/efi entry is noauto and unchecked until then (the label may name another
# system's EFI partition); pinned, it is mounted at boot and checked like any other.
rewrite_fstab() {
    local fstab=$1 root_uuid=$2 esp_uuid=$3 rec_uuid=${4:-}
    if ! valid_partuuid "$root_uuid" || ! valid_partuuid "$esp_uuid"; then
        return 1
    fi
    sed -i -e "s|^PARTLABEL=hitch-root\([[:space:]]\)|PARTUUID=$root_uuid\1|" \
        -e "s|^PARTLABEL=hitch-esp\([[:space:]]\)|PARTUUID=$esp_uuid\1|" \
        -e "/^PARTUUID=${esp_uuid}[[:space:]]/{s/,noauto//;s/[[:space:]]0[[:space:]]*\$/\t1/}" "$fstab"
    if [[ -n $rec_uuid ]] && valid_partuuid "$rec_uuid"; then
        sed -i -e "s|^PARTLABEL=hitch-recovery\([[:space:]]\)|PARTUUID=$rec_uuid\1|" "$fstab"
    fi
}

# This system's partition labelled $1 on its drive $2, whose root is $3. Several systems can
# share a drive, each with its own hitch-esp before its root: take the nearest one before the
# root, else the first on the drive.
own_part() {
    local label=$1 disk=$2 root=$3 rootnum="" name partlabel n best="" first=""
    local sys=${SYS_BLOCK:-/sys/class/block}
    rootnum=$(cat "$sys/$(basename "$root")/partition" 2>/dev/null) || rootnum=""
    while read -r name partlabel; do
        [[ $partlabel == "$label" ]] || continue
        [[ -z $first ]] && first=$name
        n=$(cat "$sys/$(basename "$name")/partition" 2>/dev/null) || continue
        if [[ $rootnum =~ ^[0-9]+$ && $n =~ ^[0-9]+$ ]] && ((n < rootnum)); then
            best=$name
        fi
    done < <(lsblk -lnpo NAME,PARTLABEL "$disk")
    [[ -n ${best:-$first} ]] && printf '%s\n' "${best:-$first}"
    return 0
}

# On OSTree / bootc systems, `/` is a composefs/overlay mount while `/sysroot`
# holds the real block device. Return the underlying block device path.
root_source() {
    local src
    src=$(findmnt -no SOURCE / 2>/dev/null || true)
    src=${src%%\[*\]}
    if [[ ! -b $src ]] && mountpoint -q /sysroot 2>/dev/null; then
        src=$(findmnt -no SOURCE /sysroot 2>/dev/null || true)
        src=${src%%\[*\]}
    fi
    [[ -n $src ]] && printf '%s\n' "$src"
}

# Every drive Hitch writes has the same partition labels but its own GPT GUIDs. Switch
# fstab to this drive's GUIDs, so two Hitch drives in one PC never mount each other.
pin_fstab() {
    local fstab=/etc/fstab src dev disk esp rec root_uuid esp_uuid="" rec_uuid=""
    if [[ -e /etc/NIXOS && -L $fstab ]]; then
        src=$(root_source) || return 0
        dev=$(readlink -f "$src")
        disk="/dev/$(lsblk -no PKNAME "$dev" | head -n1)"
        root_uuid=$(lsblk -no PARTUUID "$dev")
        esp=$(own_part hitch-esp "$disk" "$dev")
        [[ -n $esp ]] && esp_uuid=$(lsblk -no PARTUUID "$esp")
        if valid_partuuid "$root_uuid" && valid_partuuid "$esp_uuid"; then
            mkdir -p /etc/nixos
            {
                echo '{ lib, ... }:'
                echo '{'
                echo "  fileSystems.\"/\".device = lib.mkForce \"/dev/disk/by-partuuid/$root_uuid\";"
                echo "  fileSystems.\"/boot\".device = lib.mkForce \"/dev/disk/by-partuuid/$esp_uuid\";"
                if [[ -n ${CONF[hostname]:-} ]] && valid_hostname "${CONF[hostname]}"; then
                    echo "  networking.hostName = lib.mkForce \"${CONF[hostname]}\";"
                fi
                if [[ -n ${CONF[timezone]:-} ]] && valid_timezone "${CONF[timezone]}"; then
                    echo "  time.timeZone = lib.mkForce \"${CONF[timezone]}\";"
                fi
                echo '}'
            } >/etc/nixos/hitch-device.nix
            log "fstab now uses this drive's PARTUUIDs"
        fi
        return 0
    fi
    grep -q '^PARTLABEL=hitch-' "$fstab" 2>/dev/null || return 0
    src=$(root_source) || return 0
    dev=$(readlink -f "$src")
    disk="/dev/$(lsblk -no PKNAME "$dev" | head -n1)"
    root_uuid=$(lsblk -no PARTUUID "$dev")
    esp=$(own_part hitch-esp "$disk" "$dev")
    [[ -n $esp ]] && esp_uuid=$(lsblk -no PARTUUID "$esp")
    rec=$(own_part hitch-recovery "$disk" "$dev")
    [[ -n $rec ]] && rec_uuid=$(lsblk -no PARTUUID "$rec")
    if rewrite_fstab "$fstab" "$root_uuid" "$esp_uuid" "$rec_uuid"; then
        log "fstab now uses this drive's PARTUUIDs"
    else
        log "could not read this drive's PARTUUIDs; fstab keeps the partition labels"
    fi
}

grow_root() {
    local src dev disk partnum fstype
    src=$(root_source) || return 0
    dev=$(readlink -f "$src")
    fstype=$(findmnt -no FSTYPE /)
    if [[ $fstype == overlay || $fstype == composefs ]] && mountpoint -q /sysroot 2>/dev/null; then
        fstype=$(findmnt -no FSTYPE /sysroot)
    fi
    disk="/dev/$(lsblk -no PKNAME "$dev" | head -n1)"
    partnum=$(cat "/sys/class/block/$(basename "$dev")/partition" 2>/dev/null) || return 0
    [[ -b $disk && -n $partnum ]] || { log "could not find the root disk, not growing"; return 0; }

    log "growing $dev (partition $partnum of $disk, $fstype)"
    # The image was smaller than the drive: move the backup GPT header to the real end first.
    sfdisk --relocate gpt-bak-std "$disk" >/dev/null 2>&1 || true
    if echo ', +' | sfdisk --no-reread --no-tell-kernel -N "$partnum" "$disk" >/dev/null 2>&1; then
        partx -u "$disk" 2>/dev/null || true
    else
        log "partition already fills the drive or could not grow"
    fi
    case $fstype in
        ext4|ext3|ext2) resize2fs "$dev" >/dev/null 2>&1 ;;
        btrfs) btrfs filesystem resize max / >/dev/null 2>&1 ;;
        xfs) xfs_growfs / >/dev/null 2>&1 ;;
        *) log "don't know how to grow $fstype" ;;
    esac
}

admin_group() {
    if getent group sudo >/dev/null; then echo sudo; elif getent group wheel >/dev/null; then echo wheel; fi
}

create_user() {
    local user=${CONF[username]:-} hash=${CONF[password_hash]:-} name=${CONF[full_name]:-}
    if [[ -z $user ]]; then
        if [[ ${CONF[account]:-} == ask ]]; then
            log "no account preset; asking for it before the login screen"
            mkdir -p "$(dirname "$ASK_MARK")" && : >"$ASK_MARK"
        else
            log "no account preset; the system's own setup will ask"
        fi
        return 0
    fi
    valid_username "$user" || { log "invalid username '$user', skipping account"; return 0; }
    valid_hash "$hash" || { log "missing or invalid password hash, skipping account"; return 0; }
    [[ -n $name ]] && ! valid_full_name "$name" && name=""

    if id "$user" >/dev/null 2>&1; then
        log "user $user already exists, only updating the password"
    else
        log "creating user $user"
        useradd --create-home --shell /bin/bash ${name:+--comment "$name"} "$user"
    fi
    printf '%s:%s\n' "$user" "$hash" | chpasswd -e

    if [[ ${CONF[admin]:-no} == yes ]]; then
        local g
        g=$(admin_group)
        [[ -n $g ]] && usermod -aG "$g" "$user"
    fi
    [[ ${CONF[force_password_change]:-no} == yes ]] && chage -d 0 "$user"

    skip_setup_wizards "$user"
}

# The account exists now, so the distro's own first-run account wizard is not needed.
skip_setup_wizards() {
    local user=$1 home
    home=$(getent passwd "$user" | cut -d: -f6)
    if [[ -n $home ]]; then
        install -d -o "$user" -g "$(id -gn "$user")" "$home/.config"
        : > "$home/.config/gnome-initial-setup-done"
        chown "$user:$(id -gn "$user")" "$home/.config/gnome-initial-setup-done"
    fi
    # Fedora's initial-setup and Ubuntu's OEM config only run when enabled; turn them off.
    systemctl disable --now initial-setup.service >/dev/null 2>&1 || true
    systemctl disable --now oem-config.service >/dev/null 2>&1 || true
}

cleanup() {
    local f=$1
    if [[ -n $f && -f $f ]]; then
        log "removing $f"
        shred -u "$f" 2>/dev/null || rm -f "$f"
    fi
    mkdir -p "$(dirname "$DONE_MARK")"
    date -Is > "$DONE_MARK"
    systemctl disable hitch-firstboot.service >/dev/null 2>&1 || true
}

# The first boot's log says whether the firmware has Secure Boot on (helps when a PC won't boot
# a drive later).
# The SecureBoot variable: 4 attribute bytes, then 1 (on) or 0 (off). Read with `tail -c 1`:
# `od -j` read it as off on Ubuntu 26.10 (Rust coreutils) while Secure Boot was on.
secure_boot_on() {
    local b
    b=$(tail -c 1 "$1" 2>/dev/null | tr -d '\0')
    [[ $b == $'\x01' ]]
}

log_secure_boot() {
    local var=${SB_VAR:-/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c}
    if [[ ! -d /sys/firmware/efi ]]; then
        log "booted without UEFI"
    elif [[ -r $var ]]; then
        if secure_boot_on "$var"; then log "Secure Boot is on"; else log "Secure Boot is off"; fi
    else
        log "Secure Boot is off (this firmware has no Secure Boot)"
    fi
}

# The language and keyboard Hitch set, for the log (read as text, never sourced).
log_language() {
    local lang kb
    lang=$(sed -n 's/^LANG=//p' /etc/default/locale /etc/locale.conf 2>/dev/null | tr -d '"' | head -n1)
    kb=$(sed -n 's/^XKBLAYOUT=//p' /etc/default/keyboard /etc/vconsole.conf 2>/dev/null | tr -d '"' | head -n1)
    [[ -n $kb ]] || kb=$(sed -n 's/^KEYMAP=//p' /etc/vconsole.conf 2>/dev/null | tr -d '"' | head -n1)
    log "language ${lang:-unset}, keyboard ${kb:-unset}"
}

# Mount this drive's own hitch-esp partition at /boot/efi. fstab names it by label until
# pin_fstab runs, and every Hitch drive has a hitch-esp: with two in one PC, /boot/efi may hold
# the other drive's ESP (and its firstboot.conf). The entry is also `nofail`, so it may be
# missing. Either way, put this drive's own there.
mount_own_esp() {
    local src dev disk esp cur
    # The partitions' labels come from udev (the ESP's fstab entry no longer makes systemd
    # wait for them).
    udevadm settle --timeout=30 >/dev/null 2>&1 || true
    src=$(root_source) || return 0
    dev=$(readlink -f "$src")
    disk="/dev/$(lsblk -no PKNAME "$dev" | head -n1)"
    esp=$(own_part hitch-esp "$disk" "$dev")
    if [[ -z $esp ]]; then
        log "found no hitch-esp partition on $disk"
        return 0
    fi
    if cur=$(findmnt -no SOURCE /boot/efi 2>/dev/null); then
        [[ $(readlink -f "$cur") == "$(readlink -f "$esp")" ]] && return 0
        if umount /boot/efi; then
            log "/boot/efi held $cur, another drive's EFI partition"
        else
            log "could not unmount $cur from /boot/efi"
            return 0
        fi
    fi
    mkdir -p /boot/efi
    if mount "$esp" /boot/efi; then
        log "mounted $esp at /boot/efi"
    else
        log "could not mount $esp"
    fi
}

# In "This PC only" mode, register a named UEFI NVRAM boot entry pointing at this drive's
# EFI fallback loader (\EFI\BOOT\BOOTX64.EFI) without changing the PC's default boot order.
register_boot_entry() {
    local label=${CONF[boot_label]:-} src dev disk esp part
    [[ -n $label ]] || return 0
    [[ -d /sys/firmware/efi ]] || return 0
    command -v efibootmgr >/dev/null || return 0
    if efibootmgr 2>/dev/null | grep -Fq "$label"; then
        log "UEFI boot entry '$label' already present"
        return 0
    fi
    src=$(root_source) || return 0
    dev=$(readlink -f "$src")
    disk="/dev/$(lsblk -no PKNAME "$dev" | head -n1)"
    esp=$(own_part hitch-esp "$disk" "$dev")
    [[ -n $esp ]] || return 0
    part=$(lsblk -no PARTN "$esp" 2>/dev/null | head -n1)
    [[ $part =~ ^[0-9]+$ ]] || part=1
    if efibootmgr --create-only --disk "$disk" --part "$part" --label "$label" \
        --loader '\EFI\BOOT\BOOTX64.EFI' >/dev/null 2>&1; then
        log "registered UEFI boot entry '$label'"
    else
        log "could not register UEFI boot entry '$label' (firmware may disallow NVRAM writes)"
    fi
}

find_conf() {
    local c
    for c in "${CONF_CANDIDATES[@]}"; do
        [[ -f $c ]] && { echo "$c"; return 0; }
    done
    return 1
}

main() {
    [[ $EUID -eq 0 ]] || { echo "hitch-firstboot must run as root" >&2; exit 1; }
    [[ -e $DONE_MARK ]] && { log "already done"; exit 0; }

    log_secure_boot
    log_language
    local conf
    mount_own_esp
    conf=$(find_conf) || conf=""
    [[ -n $conf ]] && read_conf "$conf"

    new_identity
    set_hostname
    set_timezone
    pin_fstab
    register_boot_entry
    grow_root
    create_user
    # Growing the root partition re-reads the partition table; on a drive with several systems
    # (each with a hitch-esp), the by-label link can move and systemd then unmounts /boot/efi.
    # Mount this drive's own again, so its firstboot.conf (with the hash) is really removed.
    [[ -n $conf ]] && mount_own_esp
    cleanup "$conf"
    log "done"
}

# Allow tests to source the functions without running anything.
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    main "$@"
fi
