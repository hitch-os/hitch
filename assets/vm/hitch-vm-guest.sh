#!/bin/sh
# Hitch builder VM: runs once at the end of Alpine's boot (OpenRC `local` service).
# Finds its disks by serial number, installs the tools the builder needs from Alpine's signed
# repositories, runs `hitch-build ubuntu` with the job's arguments (one per line, never
# evaluated), and powers off. Builder events go to the second serial port; everything else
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
iso=$(disk_with_serial hitch-iso) || fail "the builder VM found no ISO disk"
out=$(disk_with_serial hitch-out) || fail "the builder VM found no output disk"

mkdir -p /mnt/hitch
mount -t vfat -o ro "$config" /mnt/hitch || fail "the builder VM could not read its config disk"

log_event "builder VM: installing tools"
cp /mnt/hitch/repositories /etc/apk/repositories
tries=0
# shellcheck disable=SC2046 # one package name per word, from our own list
until apk add --no-progress $(cat /mnt/hitch/packages); do
    tries=$((tries + 1))
    [ "$tries" -ge 5 ] && fail "the builder VM could not install its tools (is this PC online?)"
    sleep 5
done
for m in loop squashfs erofs overlay isofs ext4 vfat; do
    modprobe "$m" 2>/dev/null || true
done

install -m 0755 /mnt/hitch/hitch-build /usr/local/bin/hitch-build
if [ -r /mnt/hitch/hitch-setup ]; then
    install -m 0755 /mnt/hitch/hitch-setup /usr/local/bin/hitch-setup
fi
set --
while IFS= read -r arg; do
    set -- "$@" "$arg"
done </mnt/hitch/job

builder=ubuntu
if [ -r /mnt/hitch/builder ]; then
    IFS= read -r builder </mnt/hitch/builder
fi
case "$builder" in
    ubuntu|debian|fedora|opensuse|arch) ;;
    *) fail "unknown builder: $builder" ;;
esac

log_event "builder VM: building"
mkdir -p /tmp/hitch-work
hitch-build "$builder" --iso "$iso" --out "$out" --force --work /tmp/hitch-work "$@" >"$events"
finish $?
