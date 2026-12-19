#!/bin/bash
# Several systems on one drive, with a shared start menu (roadmap: multi-boot).
#
#   ci/multiboot-test.sh <hitch-build> <hitch-helper> <system> <system>...
#   system: distro[:release[:flavour]], as for ci/boot-test.sh, e.g. ubuntu:24.04:live-server
#
# Each system is built and personalised as for a drive of its own (ci/boot-test.sh with
# HITCH_STAGE=image, hostname hitch-sN). Then `hitch-helper add` puts them on one drive (a
# drive file here), as the app does on a real drive. Layouts (MB_LAYOUTS, default "blank"):
#   blank     an empty drive: a hitch-menu EFI partition, then every system
#   existing  a drive that already holds an OS and files: the last system named plays that
#             OS (its partitions where its own image has them, its EFI partition kept), then
#             an NTFS "Data" partition full of files; the other systems are added in the free
#             space, the menu goes into the existing EFI partition. Afterwards the Data
#             partition must be byte-for-byte unchanged. The menu needs Fedora's signed loader
#             (it reads its menu from its own folder): name a Fedora system.
#   windows   a Windows To Go drive made by Hitch (MB_WINDOWS_IMG: its os.img from
#             `hitch-build windows`) on a larger drive; every system is added in the free space,
#             the menu goes into Windows' EFI partition. The Windows partition must stay
#             byte-for-byte unchanged while the Linux systems start, then Windows is started
#             from the menu and must change it (it ran); a screenshot is kept (windows.ppm).
#   windows-full  the same Windows To Go drive with no free space (as the app writes it): the
#             first system is added with `--make-room`, which shrinks Windows' NTFS; every
#             Windows file must read the same afterwards (ntfs-3g), then system 1 and Windows
#             must start from the menu.
#   windows-sized  the Windows To Go drive with 16 GiB more; the first system is added with
#             `--size` (its image plus 2 GiB): after its first start its root file system must
#             fill exactly that, the rest must still be free, and Windows must start.
#   linux-full  the last system named as the Linux already on a drive it fills (its root grown
#             to the end, as its first start would); the first system is added with
#             `--make-room`, which shrinks that ext4 root: every file in it must read the same
#             afterwards and e2fsck must find it clean, then both must start from the menu.
#   btrfs-full  a data drive: one btrfs partition with files filling it; the first system is
#             added with `--make-room`: the files must read the same, `btrfs check` must pass,
#             and the system must start from the menu. Needs btrfs-progs.
#   solo      no menu: the first system's own drive (for comparison)
# The drive is then booted once per system, picking it in the menu, and each must run its own
# first start (ci/boot-test.sh with HITCH_STAGE=boot): hostname, fstab pinned to its own
# partitions, account, its firstboot.conf removed.
#
# Needs what ci/boot-test.sh needs, plus sfdisk (util-linux), jq, and ntfs-3g for `existing`.
# The -full layouts run the helper with sudo (loop devices, mounts), keeping PATH.
# MB_REUSE=yes keeps system images built by an earlier run.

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
MENU_MIB=256
DATA_MIB=1024

# --- 1. Each system, as for its own drive --------------------------------------------------
n=${#specs[@]}
for ((i = 1; i <= n; i++)); do
    IFS=: read -r distro release flavour <<<"${specs[i - 1]}"
    say "System $i of $n: $distro ${release:-newest} ${flavour:-default}"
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
image_sectors() { # every partition of the images given, aligned
    local total=0 f size
    for f in "$@"; do
        while IFS=$'\t' read -r _ size _ _ _; do
            total=$(align $((total + size)))
        done < <(parts "$f")
    done
    echo "$total"
}

loop=""
attach() { loop=$(sudo losetup --find --show --partscan drive.img); sudo udevadm settle 2>/dev/null || true; }
detach() {
    sudo umount -q "$work/menu" "$work/data" 2>/dev/null || true
    [[ -n $loop ]] && sudo losetup -d "$loop"
    loop=""
}
trap detach EXIT
mkdir -p menu data

# hitch-helper add, as the app runs it. Its last event names the menu's entries.
helper_add() { # system numbers to add (ADD_ARGS: more helper options, ADD_SUDO=sudo)
    local args=() i
    for i in "$@"; do
        args+=(--system "s$i/os.img" --name "$i=${specs[i - 1]}")
    done
    # shellcheck disable=SC2086 # ADD_ARGS: words
    ${ADD_SUDO:-} "$helper_bin" add --drive-file drive.img "${args[@]}" ${ADD_ARGS:-} --verify | tee add.log |
        grep -v '"event":"progress"'
    grep '"event":"added"' add.log | tail -n 1 | jq -r '.menu[]' >menu.txt
    echo "start menu:"
    nl -v0 menu.txt
}

# Which menu entry starts system $1: its name, or for the OS already on the drive (named by
# its loader folder), the entry that is no system's name.
entry_of() {
    local i=$1 k=0 name
    while IFS= read -r name; do
        [[ $name == "${specs[i - 1]}" ]] && { echo "$k"; return; }
        k=$((k + 1))
    done <menu.txt
    k=0
    while IFS= read -r name; do
        if ! printf '%s\n' "${specs[@]}" | grep -qxF -- "$name"; then echo "$k"; return; fi
        k=$((k + 1))
    done <menu.txt
    echo "no menu entry for system $i" >&2
    return 1
}

# Start Windows from the menu (the entry that is no system's name) and check it ran: it writes
# to its own partition. A screenshot is kept.
start_windows() { # layout
    local layout=$1 k=0 win_entry="" name qemu
    while IFS= read -r name; do
        printf '%s\n' "${specs[@]}" | grep -qxF -- "$name" || win_entry=$k
        k=$((k + 1))
    done <menu.txt
    set_default "$win_entry"
    say "Layout $layout: starting Windows (entry $win_entry) for ${MB_WINDOWS_SECS:-240} s"
    ovmf=${OVMF_DIR:-/usr/share/OVMF}
    cp "$ovmf/OVMF_VARS_4M.ms.fd" win-vars.fd
    rm -f win-serial.log win-monitor.sock windows.ppm
    qemu-system-x86_64 \
        -machine q35,smm=on -accel kvm -cpu host -m "${BOOT_MEM:-3072}" -smp 2 \
        -global driver=cfi.pflash01,property=secure,value=on \
        -drive if=pflash,format=raw,unit=0,readonly=on,file="$ovmf/OVMF_CODE_4M.secboot.fd" \
        -drive if=pflash,format=raw,unit=1,file=win-vars.fd \
        -device qemu-xhci \
        -drive if=none,id=stick,format=raw,file=drive.img \
        -device usb-storage,drive=stick,removable=on,bootindex=0 \
        -vga std -display none -monitor unix:win-monitor.sock,server,nowait \
        -serial file:win-serial.log &
    qemu=$!
    sleep "${MB_WINDOWS_SECS:-240}"
    python3 - <<'PY' || true
import socket, time
s = socket.socket(socket.AF_UNIX)
s.connect("win-monitor.sock")
s.sendall(b"screendump windows.ppm\n")
time.sleep(2)
s.close()
PY
    sleep 2
    kill "$qemu" 2>/dev/null || true
    wait "$qemu" 2>/dev/null || true
    cp windows.ppm "$layout-windows.ppm" 2>/dev/null || true
    grep -a 'hitch-menu: starting' win-serial.log || true
    attach
    if grep -aq 'hitch-menu: starting' win-serial.log &&
        [[ $(sudo sha256sum "${loop}p$win_num" | cut -d' ' -f1) != "$(cat win-raw.sha256)" ]]; then
        echo "ok:   layout $layout: Windows started from the menu (it wrote to its partition)" | tee -a results.txt
    else
        echo "FAIL: layout $layout: Windows did not start from the menu" | tee -a results.txt
        fail=1
    fi
    detach
}

# Every file in the Windows partition, hashed through ntfs-3g.
win_files() { # output file
    attach
    sudo ntfs-3g -o ro "${loop}p$win_num" data
    (cd data && sudo find . -type f -print0 | sort -z | sudo xargs -0 sha256sum) >"$1"
    sudo umount data
    detach
}

# sha256 of every hitch-esp partition on the drive, one line each, in drive order.
esp_hashes() {
    local num
    attach
    while IFS= read -r num; do
        sudo sha256sum "${loop}p$num" | cut -d' ' -f1
    done < <(sfdisk --json drive.img | jq -r '.partitiontable.partitions[] |
        select(.name == "hitch-esp") | .node | match("[0-9]+$").string')
    detach
}

# The menu starts entry $1 by default (the test cannot press keys in time).
set_default() {
    local num cfg
    num=$(sfdisk --json drive.img | jq -r --arg t "$ESP_TYPE" \
        '[.partitiontable.partitions[] | select(.type == $t)][0].node' | grep -o '[0-9]*$')
    attach
    sudo mount "${loop}p$num" menu
    while IFS= read -r cfg; do
        sudo grep -q 'Written by hitch' "$cfg" && sudo sed -i "s/^set default=.*/set default=$1/" "$cfg"
    done < <(sudo find menu -name grub.cfg)
    detach
}

boot_system() { # layout, system number
    local layout=$1 i=$2 distro release flavour
    IFS=: read -r distro release flavour <<<"${specs[i - 1]}"
    say "Layout $layout: booting system $i of $n: $distro ${release:-newest} ${flavour:-default}"
    if HITCH_STAGE=boot HITCH_DISK=$work/drive.img HITCH_HOSTNAME=hitch-s$i WORK=$work/s$i \
        "$here/boot-test.sh" "$build_bin" "$helper_bin" "$distro" "$release" "$flavour"; then
        echo "ok:   layout $layout: system $i started and ran its first start" | tee -a results.txt
    else
        echo "FAIL: layout $layout: system $i" | tee -a results.txt
        fail=1
    fi
    cp "s$i/serial.log" "$layout-s$i-serial.log" 2>/dev/null || true
}

fail=0
for layout in ${MB_LAYOUTS:-blank}; do
case $layout in
solo)
    say "Layout solo: the first system's own drive"
    cp --sparse=always s1/os.img drive.img
    truncate -s +2G drive.img
    boot_system solo 1
    ;;
blank)
    say "Layout blank: every system added to an empty drive"
    rm -f drive.img
    truncate -s $(((2048 + MENU_MIB * 2048 + $(image_sectors s*/os.img) + SLACK_MIB * 2048 + 4096) * 512)) drive.img
    helper_add $(seq 1 "$n")
    sgdisk -p drive.img
    for ((i = 1; i <= n; i++)); do
        set_default "$(entry_of "$i")"
        esp_hashes >esps-before.txt
        boot_system blank "$i"
        # Its first start must leave the other systems' EFI partitions alone (each system's
        # fstab names /boot/efi by label until it is pinned).
        esp_hashes >esps-after.txt
        if diff <(sed "${i}d" esps-before.txt) <(sed "${i}d" esps-after.txt) >/dev/null; then
            echo "ok:   layout blank: system $i left the other systems' EFI partitions unchanged" | tee -a results.txt
        else
            echo "FAIL: layout blank: system $i changed another system's EFI partition" | tee -a results.txt
            fail=1
        fi
    done
    ;;
existing)
    say "Layout existing: systems added next to an OS and files already on the drive"
    rm -f drive.img
    truncate -s $(((2048 + $(image_sectors s*/os.img) + DATA_MIB * 2048 + SLACK_MIB * 2048 + 4096) * 512)) drive.img
    sgdisk --clear drive.img >/dev/null
    # The OS already there: system n, its partitions where its own image has them.
    num=1
    next=2048
    while IFS=$'\t' read -r start size type uuid name; do
        args=(-n "$num:$start:$((start + size - 1))" -t "$num:$type" -u "$num:$uuid")
        [[ $name != - ]] && args+=(-c "$num:$name")
        sgdisk "${args[@]}" drive.img >/dev/null
        dd if="s$n/os.img" of=drive.img bs=4M status=none conv=notrunc,sparse \
            iflag=skip_bytes,count_bytes oflag=seek_bytes \
            skip=$((start * 512)) seek=$((start * 512)) count=$((size * 512))
        next=$(align $((start + size)))
        num=$((num + 1))
    done < <(parts "s$n/os.img")
    # Its files.
    data_num=$num
    sgdisk -n "$num:$next:$((next + DATA_MIB * 2048 - 1))" -t "$num:$DATA_TYPE" -c "$num:Data" drive.img >/dev/null
    attach
    sudo mkfs.ntfs -q -f -L Data -p "$next" -H 255 -S 63 "${loop}p$data_num"
    sudo ntfs-3g "${loop}p$data_num" data
    for ((k = 1; k <= 40; k++)); do
        sudo head -c $((RANDOM * 512)) /dev/urandom | sudo tee "data/file-$k.bin" >/dev/null
    done
    sudo mkdir -p "data/Folder with spaces/Ünïcödé"
    echo "kept by hitch" | sudo tee "data/Folder with spaces/Ünïcödé/note.txt" >/dev/null
    (cd data && sudo find . -type f -print0 | sort -z | sudo xargs -0 sha256sum) >data.sha256
    sudo umount data
    sudo sha256sum "${loop}p$data_num" | cut -d' ' -f1 >data-raw.sha256
    echo "Data partition: $(wc -l <data.sha256) files, sha256 $(cat data-raw.sha256)"
    detach
    sgdisk -p drive.img
    helper_add $(seq 1 $((n - 1)))
    sgdisk -p drive.img
    for ((i = 1; i <= n; i++)); do
        set_default "$(entry_of "$i")"
        boot_system existing "$i"
    done
    attach
    raw=$(sudo sha256sum "${loop}p$data_num" | cut -d' ' -f1)
    sudo ntfs-3g -o ro "${loop}p$data_num" data
    if [[ $raw == "$(cat data-raw.sha256)" ]] && (cd data && sudo sha256sum --quiet -c "$work/data.sha256"); then
        echo "ok:   layout existing: the files already on the drive are unchanged" | tee -a results.txt
    else
        echo "FAIL: layout existing: the files already on the drive changed" | tee -a results.txt
        fail=1
    fi
    detach
    ;;
windows)
    say "Layout windows: systems added next to Windows To Go"
    [[ -f ${MB_WINDOWS_IMG:-} ]] || { echo "MB_WINDOWS_IMG: a Windows To Go os.img" >&2; exit 2; }
    rm -f drive.img
    cp --sparse=always "$MB_WINDOWS_IMG" drive.img
    truncate -s +$((($(image_sectors s*/os.img) + SLACK_MIB * 2048 + 4096) * 512)) drive.img
    sgdisk -e drive.img >/dev/null # the backup table to the drive's new end
    win_num=$(parts drive.img | awk -F'\t' '$5 == "hitch-win" {print NR}')
    [[ -n $win_num ]] || { echo "no hitch-win partition in $MB_WINDOWS_IMG" >&2; exit 2; }
    attach
    sudo sha256sum "${loop}p$win_num" | cut -d' ' -f1 >win-raw.sha256
    detach
    sgdisk -p drive.img
    helper_add $(seq 1 "$n")
    sgdisk -p drive.img
    for ((i = 1; i <= n; i++)); do
        set_default "$(entry_of "$i")"
        boot_system windows "$i"
    done
    attach
    if [[ $(sudo sha256sum "${loop}p$win_num" | cut -d' ' -f1) == "$(cat win-raw.sha256)" ]]; then
        echo "ok:   layout windows: the Windows partition is unchanged" | tee -a results.txt
    else
        echo "FAIL: layout windows: the Windows partition changed" | tee -a results.txt
        fail=1
    fi
    detach
    start_windows windows
    detach
    ;;
windows-sized)
    say "Layout windows-sized: a system given a size next to Windows To Go"
    [[ -f ${MB_WINDOWS_IMG:-} ]] || { echo "MB_WINDOWS_IMG: a Windows To Go os.img" >&2; exit 2; }
    rm -f drive.img
    cp --sparse=always "$MB_WINDOWS_IMG" drive.img
    truncate -s +16G drive.img
    sgdisk -e drive.img >/dev/null
    win_num=$(parts drive.img | awk -F'\t' '$5 == "hitch-win" {print NR}')
    size=$((($(image_sectors s1/os.img) + 2 * 1024 * 2048) * 512))
    ADD_ARGS="--size 1=$size" helper_add 1
    sgdisk -p drive.img
    set_default "$(entry_of 1)"
    boot_system windows-sized 1
    sgdisk -p drive.img
    root_num=$(parts drive.img | awk -F'\t' '$5 == "hitch-root" {print NR}')
    esp_start=$(parts drive.img | awk -F'\t' -v n=$((root_num - 1)) 'NR == n {print $1}')
    read -r root_start root_size < <(parts drive.img | awk -F'\t' -v n="$root_num" 'NR == n {print $1, $2}')
    given=$(((root_start + root_size - esp_start) * 512))
    free=$(sgdisk -p drive.img | sed -n 's/^Total free space is \([0-9]*\) sectors.*/\1/p')
    attach
    fs=$(sudo dumpe2fs -h "${loop}p$root_num" 2>/dev/null |
        awk -F: '/^Block count/ {c = $2} /^Block size/ {b = $2} END {print c * b}')
    detach
    echo "given $given bytes (asked $size), root partition $((root_size * 512)), file system $fs, free $((free * 512))"
    if ((given >= size && given < size + 2 * 1048576 && fs > root_size * 512 - 2 * 1048576 &&
        free * 512 > 4 * 1024 * 1048576)); then
        echo "ok:   layout windows-sized: the system grew to its size and no further; the rest is free" | tee -a results.txt
    else
        echo "FAIL: layout windows-sized: sizes as above" | tee -a results.txt
        fail=1
    fi
    start_windows windows-sized
    ;;
windows-full)
    say "Layout windows-full: a system added next to Windows To Go that fills its drive"
    [[ -f ${MB_WINDOWS_IMG:-} ]] || { echo "MB_WINDOWS_IMG: a Windows To Go os.img" >&2; exit 2; }
    rm -f drive.img
    cp --sparse=always "$MB_WINDOWS_IMG" drive.img
    win_num=$(parts drive.img | awk -F'\t' '$5 == "hitch-win" {print NR}')
    sgdisk -p drive.img
    win_files win-files-before.sha256
    echo "Windows partition: $(wc -l <win-files-before.sha256) files"
    attach
    sudo sha256sum "${loop}p$win_num" | cut -d' ' -f1 >win-raw.sha256
    detach
    ADD_SUDO=sudo ADD_ARGS=--make-room helper_add 1
    sudo chown "$(id -u):$(id -g)" drive.img
    sgdisk -p drive.img
    win_files win-files-shrunk.sha256
    if cmp -s win-files-before.sha256 win-files-shrunk.sha256; then
        echo "ok:   layout windows-full: every Windows file reads the same after the shrink" | tee -a results.txt
    else
        echo "FAIL: layout windows-full: Windows files changed in the shrink" | tee -a results.txt
        diff win-files-before.sha256 win-files-shrunk.sha256 | head -n 20
        fail=1
    fi
    attach
    sudo sha256sum "${loop}p$win_num" | cut -d' ' -f1 >win-raw.sha256 # as shrunk
    detach
    set_default "$(entry_of 1)"
    boot_system windows-full 1
    start_windows windows-full
    ;;
linux-full)
    say "Layout linux-full: a system added next to a Linux that fills its drive"
    rm -f drive.img
    cp --sparse=always "s$n/os.img" drive.img
    truncate -s +$((($(image_sectors s1/os.img) + MENU_MIB * 2048 + 12 * 1024 * 2048) * 512)) drive.img
    sgdisk -e drive.img >/dev/null
    root_num=$(parts drive.img | awk -F'\t' '$5 == "hitch-root" {print NR}')
    echo ', +' | sfdisk -q --no-reread -N "$root_num" drive.img
    attach
    sudo e2fsck -f -p "${loop}p$root_num" >/dev/null
    sudo resize2fs -p "${loop}p$root_num" >/dev/null
    sudo mount -o ro "${loop}p$root_num" data
    (cd data && sudo find . -xdev -type f -print0 | sort -z | sudo xargs -0 sha256sum) >root-before.sha256
    sudo umount data
    detach
    sgdisk -p drive.img
    echo "Linux root: $(wc -l <root-before.sha256) files"
    ADD_SUDO="sudo env PATH=$PATH" ADD_ARGS=--make-room helper_add 1
    sudo chown "$(id -u):$(id -g)" drive.img
    sgdisk -p drive.img
    attach
    # shellcheck disable=SC2024 # the log is the test's own, not root's
    if sudo e2fsck -f -n "${loop}p$root_num" >e2fsck.log 2>&1; then
        echo "ok:   layout linux-full: the shrunk ext4 is clean" | tee -a results.txt
    else
        echo "FAIL: layout linux-full: e2fsck after the shrink" | tee -a results.txt
        tail -n 20 e2fsck.log
        fail=1
    fi
    sudo mount -o ro "${loop}p$root_num" data
    (cd data && sudo find . -xdev -type f -print0 | sort -z | sudo xargs -0 sha256sum) >root-after.sha256
    sudo umount data
    detach
    if cmp -s root-before.sha256 root-after.sha256; then
        echo "ok:   layout linux-full: every file in the Linux root reads the same after the shrink" | tee -a results.txt
    else
        echo "FAIL: layout linux-full: files changed in the shrink" | tee -a results.txt
        diff root-before.sha256 root-after.sha256 | head -n 20
        fail=1
    fi
    for i in 1 "$n"; do
        set_default "$(entry_of "$i")"
        boot_system linux-full "$i"
    done
    ;;
btrfs-full)
    say "Layout btrfs-full: a system added to a drive whose btrfs partition fills it"
    rm -f drive.img
    truncate -s $(((2048 + $(image_sectors s1/os.img) + MENU_MIB * 2048 + 12 * 1024 * 2048 + 4096) * 512)) drive.img
    sgdisk --clear -n "1:2048:0" -t "1:$DATA_TYPE" -c 1:Data drive.img >/dev/null
    attach
    sudo env PATH="$PATH" mkfs.btrfs -q -f -L Data "${loop}p1"
    sudo mount "${loop}p1" data
    for ((k = 1; k <= 40; k++)); do
        sudo head -c $((RANDOM * 2048)) /dev/urandom | sudo tee "data/file-$k.bin" >/dev/null
    done
    sudo mkdir -p "data/Folder with spaces/Ünïcödé"
    echo "kept by hitch" | sudo tee "data/Folder with spaces/Ünïcödé/note.txt" >/dev/null
    (cd data && sudo find . -type f -print0 | sort -z | sudo xargs -0 sha256sum) >btrfs-before.sha256
    sudo umount data
    detach
    echo "btrfs Data: $(wc -l <btrfs-before.sha256) files"
    ADD_SUDO="sudo env PATH=$PATH" ADD_ARGS=--make-room helper_add 1
    sudo chown "$(id -u):$(id -g)" drive.img
    sgdisk -p drive.img
    attach
    # shellcheck disable=SC2024 # the log is the test's own, not root's
    if sudo env PATH="$PATH" btrfs check --readonly "${loop}p1" >btrfs-check.log 2>&1; then
        echo "ok:   layout btrfs-full: btrfs check passes after the shrink" | tee -a results.txt
    else
        echo "FAIL: layout btrfs-full: btrfs check after the shrink" | tee -a results.txt
        tail -n 20 btrfs-check.log
        fail=1
    fi
    sudo mount -o ro "${loop}p1" data
    (cd data && sudo find . -type f -print0 | sort -z | sudo xargs -0 sha256sum) >btrfs-after.sha256
    sudo umount data
    detach
    if cmp -s btrfs-before.sha256 btrfs-after.sha256; then
        echo "ok:   layout btrfs-full: every file reads the same after the shrink" | tee -a results.txt
    else
        echo "FAIL: layout btrfs-full: files changed in the shrink" | tee -a results.txt
        fail=1
    fi
    set_default "$(entry_of 1)"
    boot_system btrfs-full 1
    ;;
*)
    echo "unknown layout $layout" >&2
    exit 2
    ;;
esac
done
say "Results"
cat results.txt
exit $fail
