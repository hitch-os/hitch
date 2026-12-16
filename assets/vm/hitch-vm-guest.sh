#!/bin/sh
# Hitch builder VM: runs once at the end of Alpine's boot (OpenRC `local` service).
# Finds its disks by serial number, installs the tools the builder needs from Alpine's signed
# repositories (from the local copy the app fetched, `apk/` on the config disk, when there is
# one), runs `hitch-build <builder>` with the job's arguments (one per line, never evaluated),
# and powers off. Builder events go to the second serial port; everything else
# to the first (the console log on the host).

events=/dev/ttyS1
console=/dev/ttyS0
exec >"$console" 2>&1

say() { echo "hitch-vm: $*"; }

finish() {
    sync
    echo "HITCH-EXIT $1" >"$events"
    sleep 1
    poweroff
    exit "$1"
}

fail() {
    say "$1"
    # The message is ours: no quotes or backslashes to escape.
    printf '{"event":"error","message":"%s"}\n' "$1" >"$events"
    finish 1
}

log_event() {
    printf '{"event":"log","line":"%s"}\n' "$1" >"$events"
}

disk_with_serial() {
    for d in /sys/block/vd*; do
        [ -r "$d/serial" ] || continue
        if [ "$(cat "$d/serial")" = "$1" ]; then
            echo "/dev/${d##*/}"
            return 0
        fi
    done
    return 1
}

say "started"
config=$(disk_with_serial hitch-config) || fail "the builder VM found no config disk"

mkdir -p /mnt/hitch
mount -t vfat -o ro "$config" /mnt/hitch || fail "the builder VM could not read its config disk"

builder=ubuntu
if [ -r /mnt/hitch/builder ]; then
    IFS= read -r builder </mnt/hitch/builder
fi
# atomic and nixos pull an image and build in a container: no ISO, and a scratch disk for
# podman's images and the work folder (the VM's own filesystem is in memory).
containers=no
case "$builder" in
    ubuntu|debian|fedora|opensuse|arch) ;;
    atomic|nixos) containers=yes ;;
    *) fail "unknown builder: $builder" ;;
esac

packages=$(cat /mnt/hitch/packages)
if [ -d /mnt/hitch/apk ]; then
    # The app fetched the tools into a local repository: no network needed. apk still checks
    # the index's signature (Alpine's keys) and each package against it.
    log_event "builder VM: installing tools from the copy the app fetched"
    # The boot medium's own repository stays: it has the base system's packages, which the
    # app does not fetch.
    grep '^/media/' /etc/apk/repositories >/tmp/repositories || true
    mv /tmp/repositories /etc/apk/repositories
    for r in /mnt/hitch/apk/*; do
        [ -f "$r/x86_64/APKINDEX.tar.gz" ] && echo "$r" >>/etc/apk/repositories
    done
    # shellcheck disable=SC2086 # one package name per word, from our own list
    apk add --no-progress --no-network $packages ||
        fail "the builder VM could not install its tools from the copy the app fetched"
else
    log_event "builder VM: installing tools from Alpine"
    cp /mnt/hitch/repositories /etc/apk/repositories
    tries=0
    # shellcheck disable=SC2086
    until apk add --no-progress $packages; do
        tries=$((tries + 1))
        [ "$tries" -ge 5 ] && fail "the builder VM could not install its tools (is this PC online?)"
        sleep 5
    done
fi
out=$(disk_with_serial hitch-out) || fail "the builder VM found no output disk"
for m in loop squashfs erofs overlay isofs ext4 vfat; do
    modprobe "$m" 2>/dev/null || true
done
work=/tmp/hitch-work
set --
if [ "$containers" = yes ]; then
    scratch=$(disk_with_serial hitch-scratch) || fail "the builder VM found no scratch disk"
    mkfs.ext4 -q -F "$scratch" || fail "the builder VM could not format its scratch disk"
    mkdir -p /scratch
    mount "$scratch" /scratch || fail "the builder VM could not mount its scratch disk"
    mkdir -p /scratch/containers /scratch/work /var/lib/containers
    mount --bind /scratch/containers /var/lib/containers
    work=/scratch/work
    # Containers share the VM's network (the VM is theirs alone): no bridge, so podman
    # needs neither netavark's firewall rules nor nftables.
    mkdir -p /etc/containers
    printf '[containers]\nnetns = "host"\n' >/etc/containers/containers.conf
    # bootc wants udev (it runs `udevadm settle` and looks at /run/udev).
    udevd --daemon || fail "the builder VM could not start udev"
    udevadm trigger --action=add >/dev/null 2>&1 || true
    udevadm settle >/dev/null 2>&1 || true
    # podman needs cgroups and shared mounts.
    rc-service cgroups start >/dev/null 2>&1 || true
    mount --make-rshared /
    # Containers' temporary files on disk too, not in the VM's memory.
    export TMPDIR=/scratch/work
else
    iso=$(disk_with_serial hitch-iso) || fail "the builder VM found no ISO disk"
    set -- --iso "$iso"
fi

install -m 0755 /mnt/hitch/hitch-build /usr/local/bin/hitch-build
if [ -r /mnt/hitch/hitch-setup ]; then
    install -m 0755 /mnt/hitch/hitch-setup /usr/local/bin/hitch-setup
fi
while IFS= read -r arg; do
    set -- "$@" "$arg"
done </mnt/hitch/job

log_event "builder VM: building"
mkdir -p "$work"
hitch-build "$builder" --out "$out" --force --work "$work" "$@" >"$events"
finish $?
