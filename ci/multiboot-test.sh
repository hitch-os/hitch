#!/bin/bash
# Several systems on one drive, with a shared boot menu (roadmap: multi-boot).
#
#   ci/multiboot-test.sh <hitch-build> <hitch-helper> <system> <system>...
#   system: distro[:release[:flavour]], as for ci/boot-test.sh, e.g. ubuntu:24.04:live-server
#
# Each system is built and personalised as for a drive of its own (ci/boot-test.sh with
# HITCH_STAGE=image, hostname hitch-sN). Then one drive is put together:
#   1      hitch-menu: the boot menu, an EFI partition copied from the first system that
#          boots with Secure Boot (its signed shim + GRUB, the filesystem as Hitch's builder
#          makes it), without that system's hitch/ folder; its grub.cfg starts each system's
#          own loader (chainloader, so each system's signature is checked).
#   2...   each system's partitions as in its image (same GUIDs, labels and contents). Their
#          EFI partitions become basic data partitions, so the firmware starts only the menu.
#   then 2 GiB free, for the last system's root to grow into.
# The drive is then booted once per system, picking it in the menu, and each must run its own
# first start (ci/boot-test.sh with HITCH_STAGE=boot): hostname, fstab pinned to its own
# partitions, account.
#
# Layout `existing` (a drive that already holds an OS and files): the last system named plays
# the OS already there (its partitions first, its EFI partition kept), then an NTFS "Data"
# partition full of files, then the other systems in the free space. The menu goes into the
# existing EFI partition, in \EFI\hitch\ and \EFI\BOOT\ (the original kept in
# \EFI\hitch\previous-boot\), with Fedora's signed shim + GRUB: the one that reads grub.cfg
# from the folder it was started from (Ubuntu's always reads /EFI/ubuntu/, which may be the
# existing OS's). Afterwards the Data partition must be byte-for-byte unchanged.
#
# Needs what ci/boot-test.sh needs, plus sfdisk (util-linux), and ntfs-3g for `existing`.

set -euo pipefail

build_bin=$(realpath "$1")
helper_bin=$(realpath "$2")
shift 2
here=$(realpath "$(dirname "$0")")
specs=("$@")
work=${WORK:-$PWD/multiboot-test}
((${#specs[@]} >= 2)) || { echo "name at least two systems" >&2; exit 2; }

mkdir -p "$work"
cd "$work"
say() { printf '\n== %s\n' "$*"; }

ESP_TYPE=C12A7328-F81F-11D2-BA4B-00A0C93EC93B
DATA_TYPE=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
SLACK_MIB=2048

# --- 1. Each system, as for its own drive --------------------------------------------------
n=${#specs[@]}
for ((i = 1; i <= n; i++)); do
    IFS=: read -r distro release flavour <<<"${specs[i - 1]}"
    say "System $i of $n: $distro ${release:-newest} ${flavour:-default}"
    # MB_REUSE=yes: keep an image made by an earlier run (to try other drive layouts quickly).
    if [[ ${MB_REUSE:-no} == yes && -f s$i/os.img && -f s$i/build.log ]]; then
        echo "using s$i/os.img from an earlier run"
        continue
    fi
    HITCH_STAGE=image HITCH_HOSTNAME=hitch-s$i WORK=$work/s$i \
        "$here/boot-test.sh" "$build_bin" "$helper_bin" "$distro" "$release" "$flavour"
done

# --- 2. One drive ----------------------------------------------------------------------------
rm -f results.txt
parts() { # start size type uuid name, one partition per line (sectors of 512 bytes)
    sfdisk --json "$1" | jq -r '.partitiontable.partitions[] |
        [.start, .size, .type, .uuid, (.name // "-")] | @tsv'
}
align() { echo $((($1 + 2047) / 2048 * 2048)); }

# The menu's loader: the signed shim + GRUB of the first system that boots with Secure Boot.
src=""
for ((i = 1; i <= n; i++)); do
    if ! grep -qE 'no signed bootloader|Secure Boot off' "s$i/build.log"; then
        src=$i
        break
    fi
done
[[ -n $src ]] || src=1

# Its EFI partition (the first with the ESP type), as start and size in its image.
read -r menu_src_start menu_size < <(parts "s$src/os.img" |
    awk -F'\t' -v t="$ESP_TYPE" 'toupper($3) == t { print $1, $2; exit }')

# MB_LAYOUTS: the drive layouts to try, each built afresh from the system images and booted:
#   data  each system's EFI partition gets the basic data type (the firmware starts only the menu)
#   esp   each system's EFI partition keeps the EFI type
#   one   as data, with only the first system
#   existing  see the top of this file
#   solo  no menu: the first system's own drive, its GRUB only saying where it started from
#   regpt as solo, the partitions copied into a new partition table at the same places
layouts=${MB_LAYOUTS:-data}

DATA_MIB=1024

build_drive_existing() {
local total=0 num=1 next start size type uuid name
for ((i = 1; i <= n; i++)); do
    while IFS=$'\t' read -r start size _ _ _; do
        total=$(align $((total + size)))
    done < <(parts "s$i/os.img")
done
total=$((total + 2048 + DATA_MIB * 2048 + SLACK_MIB * 2048 + 4096))
rm -f drive.img
truncate -s $((total * 512)) drive.img
sgdisk --clear drive.img >/dev/null
esp_num=()
next=2048
# The OS already there: system n, its partitions where its own image has them.
while IFS=$'\t' read -r start size type uuid name; do
    args=(-n "$num:$start:$((start + size - 1))" -t "$num:$type" -u "$num:$uuid")
    [[ $name != - ]] && args+=(-c "$num:$name")
    sgdisk "${args[@]}" drive.img >/dev/null
    dd if="s$n/os.img" of=drive.img bs=4M status=none conv=notrunc,sparse \
        iflag=skip_bytes,count_bytes oflag=seek_bytes \
        skip=$((start * 512)) seek=$((start * 512)) count=$((size * 512))
    [[ ${type^^} == "$ESP_TYPE" && -z ${esp_num[n]:-} ]] && esp_num[n]=$num
    echo "existing OS (system $n): partition $num ${name}"
    next=$(align $((start + size)))
    num=$((num + 1))
done < <(parts "s$n/os.img")
# Its files.
data_num=$num
data_start=$next
sgdisk -n "$num:$next:$((next + DATA_MIB * 2048 - 1))" -t "$num:$DATA_TYPE" -c "$num:Data" drive.img >/dev/null
echo "existing files: partition $num Data (NTFS, $DATA_MIB MiB)"
next=$(align $((next + DATA_MIB * 2048)))
num=$((num + 1))
# The new systems, in the free space after them: what Hitch adds.
for ((i = 1; i < n; i++)); do
    while IFS=$'\t' read -r start size type uuid name; do
        if [[ ${type^^} == "$ESP_TYPE" ]]; then
            [[ -z ${esp_num[i]:-} ]] && esp_num[i]=$num
            type=$DATA_TYPE
        fi
        args=(-n "$num:$next:$((next + size - 1))" -t "$num:$type" -u "$num:$uuid")
        [[ $name != - ]] && args+=(-c "$num:$name")
        sgdisk "${args[@]}" drive.img >/dev/null
        dd if="s$i/os.img" of=drive.img bs=4M status=none conv=notrunc,sparse \
            iflag=skip_bytes,count_bytes oflag=seek_bytes \
            skip=$((start * 512)) seek=$((next * 512)) count=$((size * 512))
        echo "added system $i: partition $num ${name}"
        next=$(align $((next + size)))
        num=$((num + 1))
    done < <(parts "s$i/os.img")
done
sgdisk -p drive.img
drive_systems=$n
menu_part=${esp_num[n]:?the existing OS has no EFI partition}
}

build_drive() { # $1: layout
local layout=$1 m=$n
[[ $layout == existing ]] && { build_drive_existing; return; }
[[ $layout == one ]] && m=1
total=$(align $((2048 + menu_size)))
for ((i = 1; i <= m; i++)); do
    while IFS=$'\t' read -r _ size _ _ _; do
        total=$(align $((total + size)))
    done < <(parts "s$i/os.img")
done
total=$((total + SLACK_MIB * 2048 + 2048))
rm -f drive.img
truncate -s $((total * 512)) drive.img
sgdisk --clear drive.img >/dev/null
sgdisk -n "1:2048:$((2048 + menu_size - 1))" -t 1:ef00 -c 1:hitch-menu drive.img >/dev/null
dd if="s$src/os.img" of=drive.img bs=4M status=none conv=notrunc,sparse \
    iflag=skip_bytes,count_bytes oflag=seek_bytes \
    skip=$((menu_src_start * 512)) seek=$((2048 * 512)) count=$((menu_size * 512))

next=$(align $((2048 + menu_size)))
num=2
esp_num=()
for ((i = 1; i <= m; i++)); do
    while IFS=$'\t' read -r start size type uuid name; do
        if [[ ${type^^} == "$ESP_TYPE" ]]; then
            [[ -z ${esp_num[i]:-} ]] && esp_num[i]=$num
            [[ $layout != esp ]] && type=$DATA_TYPE
        fi
        args=(-n "$num:$next:$((next + size - 1))" -t "$num:$type" -u "$num:$uuid")
        [[ $name != - ]] && args+=(-c "$num:$name")
        sgdisk "${args[@]}" drive.img >/dev/null
        dd if="s$i/os.img" of=drive.img bs=4M status=none conv=notrunc,sparse \
            iflag=skip_bytes,count_bytes oflag=seek_bytes \
            skip=$((start * 512)) seek=$((next * 512)) count=$((size * 512))
        echo "system $i: partition $num ${name} ($((size / 2048)) MiB)"
        next=$(align $((next + size)))
        num=$((num + 1))
    done < <(parts "s$i/os.img")
    [[ -n ${esp_num[i]:-} ]] || { echo "system $i has no EFI partition" >&2; exit 1; }
done
sgdisk -p drive.img
drive_systems=$m
menu_part=1
}

menu_cfg() { # $1: the entry started by default (0 = first system)
    echo "# Written by Hitch: this drive's boot menu. Each entry starts that system's own loader."
    echo "serial --unit=0 --speed=115200"
    echo "terminal_input console serial"
    echo "terminal_output console serial"
    echo "set timeout=5"
    echo "set default=$1"
    echo "regexp --set=1:hitch_disk '^\\(([^,)]+)' \"\$cmdpath\""
    echo "if [ -z \"\$hitch_disk\" ]; then regexp --set=1:hitch_disk '^\\(?([^,)]+)' \"\$root\"; fi"
    echo "echo \"hitch-menu: started from \$cmdpath, disk \$hitch_disk\""
    for ((i = 1; i <= drive_systems; i++)); do
        echo "menuentry 'System $i: ${specs[i - 1]}' {"
        echo "    set root=(\$hitch_disk,gpt${esp_num[i]})"
        echo "    echo \"hitch-menu: starting system $i from \$root\""
        echo "    chainloader ${loader[i]}"
        echo "    boot"
        echo "}"
    done
}

# The drive's partitions through a loop device, attached only while needed (the systems
# change the partition table when they boot).
loop=""
attach() { loop=$(sudo losetup --find --show --partscan drive.img); }
detach() {
    sudo umount -q "$work/menu" "$work/src" 2>/dev/null || true
    [[ -n $loop ]] && sudo losetup -d "$loop"
    loop=""
}
trap detach EXIT
mkdir -p menu src

fail=0
for layout in $layouts; do
if [[ $layout == solo || $layout == regpt ]]; then
    say "Layout $layout: the first system's own drive"
    cp --sparse=always s1/os.img drive.img
    truncate -s +2G drive.img
    if [[ $layout == regpt ]]; then
        sgdisk --zap-all drive.img >/dev/null
        num=1
        while IFS=$'\t' read -r start size type uuid name; do
            args=(-n "$num:$start:$((start + size - 1))" -t "$num:$type" -u "$num:$uuid")
            [[ $name != - ]] && args+=(-c "$num:$name")
            sgdisk "${args[@]}" drive.img >/dev/null
            num=$((num + 1))
        done < <(parts s1/os.img)
        sgdisk -p drive.img
    fi
    attach
    sudo mount "${loop}p1" menu
    while IFS= read -r cfg; do
        # shellcheck disable=SC2016  # GRUB's variables
        { echo 'echo "hitch-solo: cmdpath=$cmdpath prefix=$prefix root=$root"'; sudo cat "$cfg"; } >solo.cfg
        sudo cp solo.cfg "$cfg"
    done < <(sudo find menu/EFI -name grub.cfg)
    detach
    IFS=: read -r distro release flavour <<<"${specs[0]}"
    if HITCH_STAGE=boot HITCH_DISK=$work/drive.img HITCH_HOSTNAME=hitch-s1 WORK=$work/s1 \
        "$here/boot-test.sh" "$build_bin" "$helper_bin" "$distro" "$release" "$flavour"; then
        echo "ok:   layout $layout: system 1" >>results.txt
    else
        echo "FAIL: layout $layout: system 1" >>results.txt
        fail=1
    fi
    cp s1/serial.log "$layout-serial.log"
    grep -a 'hitch-solo' s1/serial.log | head -n 3 || true
    continue
fi
say "Layout $layout: putting the drive together"
build_drive "$layout"
attach
if [[ $layout == existing ]]; then
    # The files already on the drive, and their checksums.
    sudo mkfs.ntfs -q -f -L Data -p "$data_start" -H 255 -S 63 "${loop}p$data_num"
    sudo mkdir -p data
    sudo ntfs-3g "${loop}p$data_num" data
    for ((k = 1; k <= 40; k++)); do
        sudo head -c $((RANDOM * 512)) /dev/urandom | sudo tee "data/file-$k.bin" >/dev/null
    done
    sudo mkdir -p "data/Folder with spaces/Ünïcödé"
    echo "kept by Hitch" | sudo tee "data/Folder with spaces/Ünïcödé/note.txt" >/dev/null
    (cd data && sudo find . -type f -print0 | sort -z | sudo xargs -0 sha256sum) >data.sha256
    sudo umount data
    sudo sha256sum "${loop}p$data_num" | cut -d' ' -f1 >data-raw.sha256
    echo "Data partition: $(wc -l <data.sha256) files, sha256 $(cat data-raw.sha256)"
fi
sudo mount "${loop}p$menu_part" menu
if [[ $layout != existing ]]; then
# Not the system's own hitch/ folder: its firstboot.conf holds a password hash (zeroed first,
# so the bytes don't stay behind in the menu partition).
if [[ -d menu/hitch ]]; then
    sudo find menu/hitch -type f -exec shred -n 0 -z {} +
    sudo rm -rf menu/hitch
fi
# Shim's fallback would add boot entries to the PC's firmware: not on a menu.
sudo find menu/EFI -iname 'fb*.efi' -delete
sudo find menu/EFI -iname '*.csv' -delete
sudo find menu/EFI -name grub.cfg -delete
fi
# GRUB reads the menu from its own folder; when it can't tell which that is (seen in QEMU:
# empty $cmdpath on a multi-system drive), Ubuntu's signed GRUB looks for the partition with
# /.disk/info and reads its /boot/grub/grub.cfg: the menu is there too.
set_default() {
    local d
    if [[ $layout == existing ]]; then
        for d in menu/EFI/BOOT/ menu/EFI/hitch/; do
            menu_cfg "$1" | sudo tee "${d}grub.cfg" >/dev/null
        done
        return
    fi
    sudo mkdir -p menu/.disk menu/boot/grub
    echo "hitch boot menu" | sudo tee menu/.disk/info >/dev/null
    for d in menu/EFI/*/ menu/boot/grub/; do
        menu_cfg "$1" | sudo tee "${d}grub.cfg" >/dev/null
    done
}
# Each system's own loader: its vendor folder's shim (or GRUB), not the removable path. Shim
# started from /EFI/BOOT runs its fallback (fbx64.efi) when that is there: it writes boot entries
# into the PC's firmware and starts the one it made, which was the menu again (Ubuntu, 2026-12-18).
loader=()
sudo mkdir -p sysesp
for ((i = 1; i <= drive_systems; i++)); do
    if ((esp_num[i] == menu_part)); then
        sudo mount --bind menu sysesp
    else
        sudo mount -o ro "${loop}p${esp_num[i]}" sysesp
    fi
    loader[i]=/EFI/BOOT/BOOTX64.EFI
    for f in sysesp/EFI/*/shimx64.efi sysesp/EFI/*/grubx64.efi; do
        [[ -f $f && ${f,,} != sysesp/efi/boot/* && ${f,,} != sysesp/efi/hitch/* ]] || continue
        loader[i]=${f#sysesp}
        break
    done
    # A desktop's disk service may still be looking at the new partition: try again shortly.
    for t in 1 2 3 4 5; do sudo umount sysesp && break; sleep "$t"; done
    echo "system $i starts from ${loader[i]}"
done
if [[ $layout == existing ]]; then
    # The menu loader: Fedora's signed shim + GRUB, from whichever system has them.
    fed=""
    for ((i = 1; i <= drive_systems; i++)); do
        if ((esp_num[i] == menu_part)); then
            sudo mount --bind menu sysesp
        else
            sudo mount -o ro "${loop}p${esp_num[i]}" sysesp
        fi
        if [[ -f sysesp/EFI/fedora/shimx64.efi && -f sysesp/EFI/fedora/grubx64.efi ]]; then
            mkdir -p fedora-loader
            sudo cp sysesp/EFI/fedora/{shimx64,grubx64,mmx64}.efi fedora-loader/
            fed=$i
        fi
        for t in 1 2 3 4 5; do sudo umount sysesp && break; sleep "$t"; done
        [[ -n $fed ]] && break
    done
    [[ -n $fed ]] || { echo "no system with Fedora's signed loader (needed for this layout)" >&2; exit 1; }
    # Keep the drive's own removable-path loader, then put the menu there and in \EFI\hitch\.
    sudo mkdir -p menu/EFI/hitch
    if [[ ! -d menu/EFI/hitch/previous-boot ]]; then
        sudo mv menu/EFI/BOOT menu/EFI/hitch/previous-boot
    fi
    sudo mkdir -p menu/EFI/BOOT
    sudo cp fedora-loader/shimx64.efi menu/EFI/BOOT/BOOTX64.EFI
    sudo cp fedora-loader/grubx64.efi fedora-loader/mmx64.efi menu/EFI/BOOT/
    sudo cp fedora-loader/{shimx64,grubx64,mmx64}.efi menu/EFI/hitch/
fi
set_default 0
echo "GRUB's built-in config (menu loader):"
sudo strings -n 4 menu/EFI/BOOT/grubx64.efi | grep -B 12 -A 20 'disk/info' | head -n 60 || true
echo "menu (loader from system $src):"
sudo find menu -type f | sort
cat menu/EFI/BOOT/grub.cfg
detach

# --- 3. Boot each system from the menu --------------------------------------------------------
for ((i = 1; i <= drive_systems; i++)); do
    attach
    sudo mount "${loop}p1" menu
    set_default $((i - 1))
    detach
    IFS=: read -r distro release flavour <<<"${specs[i - 1]}"
    say "Layout $layout: booting system $i of $drive_systems from the menu: $distro ${release:-newest} ${flavour:-default}"
    if HITCH_STAGE=boot HITCH_DISK=$work/drive.img HITCH_HOSTNAME=hitch-s$i WORK=$work/s$i \
        "$here/boot-test.sh" "$build_bin" "$helper_bin" "$distro" "$release" "$flavour"; then
        echo "ok:   layout $layout: system $i started from the menu and ran its first start"
        echo "ok:   layout $layout: system $i" >>results.txt
    else
        echo "FAIL: layout $layout: system $i"
        echo "FAIL: layout $layout: system $i" >>results.txt
        fail=1
    fi
done
if [[ $layout == existing ]]; then
    attach
    sudo udevadm settle 2>/dev/null || true
    raw=$(sudo sha256sum "${loop}p$data_num" | cut -d' ' -f1)
    sudo ntfs-3g -o ro "${loop}p$data_num" data
    if [[ $raw == "$(cat data-raw.sha256)" ]] && (cd data && sudo sha256sum --quiet -c "$work/data.sha256"); then
        echo "ok:   layout existing: the files already on the drive are unchanged" | tee -a results.txt
    else
        echo "FAIL: layout existing: the files already on the drive changed" | tee -a results.txt
        fail=1
    fi
    sudo umount data
    detach
fi
done
say "Results"
cat results.txt
exit $fail
