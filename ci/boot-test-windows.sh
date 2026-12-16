#!/usr/bin/env bash
# Windows To Go boot test, made on Linux as Hitch does there:
#   ci/boot-test-windows.sh <hitch-build> <hitch-helper>
#
# Builds from Microsoft's Windows 11 Enterprise evaluation ISO (portable, preset account),
# gives the image new GPT GUIDs as the writer does for every drive (so the BCD has to follow),
# boots it as a USB stick with UEFI Secure Boot, lets Windows set itself up, shuts it down
# with the power button, then checks on the disk that setup finished and that the host's
# disks are kept offline.
#
# Env: WORK (work folder), WIN_ISO_URL (another ISO link), WIN_MINUTES (time Windows gets
# before the power button, default 35). Needs root (sudo), KVM, qemu-system-x86, ovmf,
# wimtools, ntfs-3g, gdisk, dosfstools, libwin-hivex-perl, libhivex-bin, python3, curl.
set -euo pipefail

build=$(realpath "$1")
helper=$(realpath "$2")
work=${WORK:-$PWD/boot-test}
mkdir -p "$work"
cd "$work"
say() { echo "== $*"; }

# --- 1. The ISO, from Microsoft's servers ----------------------------------------------
# Microsoft publishes no checksum list for evaluation ISOs; the link must end on microsoft.com.
url=${WIN_ISO_URL:-"https://go.microsoft.com/fwlink/?linkid=2289031&clcid=0x409&culture=en-us&country=us"}
if [[ ! -s win.iso ]]; then
    say "Fetching the Windows 11 Enterprise evaluation ISO"
    final=$(curl -fL --retry 3 -o win.iso -w '%{url_effective}' "$url")
    echo "from $final"
    host=${final#https://}
    host=${host%%/*}
    [[ $final == https://* && ($host == microsoft.com || $host == *.microsoft.com) ]] || {
        echo "the ISO did not come from microsoft.com: $final"
        exit 1
    }
fi
ls -l win.iso

# --- 2. Build on Linux, then new GUIDs as the writer gives every drive -------------------
say "Building Windows To Go"
rm -f os.img
set +e
sudo "$build" windows --iso win.iso --out os.img --size-mib 40960 --hostname HITCH-CI \
    --username ci --full-name "Hitch CI" --password hitch-ci-password \
    --work "$work/build" 2>&1 | tee build.log
code=${PIPESTATUS[0]}
set -e
[[ $code == 0 ]] || { echo "build failed ($code)"; exit 1; }
sudo chown "$(id -u):$(id -g)" os.img
sgdisk -p os.img
"$helper" personalize --image-file os.img
sgdisk -p os.img

# --- 3. Boot as a USB stick, Secure Boot on -----------------------------------------------
say "Booting Windows"
cp /usr/share/OVMF/OVMF_VARS_4M.ms.fd vars.fd
qemu-system-x86_64 \
    -machine q35,smm=on -accel kvm -cpu host -m 4096 -smp "$(nproc)" \
    -global driver=cfi.pflash01,property=secure,value=on \
    -drive if=pflash,format=raw,unit=0,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.secboot.fd \
    -drive if=pflash,format=raw,unit=1,file=vars.fd \
    -device qemu-xhci \
    -drive if=none,id=stick,format=raw,file=os.img,cache=unsafe \
    -device usb-storage,drive=stick,removable=on,bootindex=0 \
    -nic none -vga std -display none \
    -monitor unix:monitor.sock,server,nowait &
qemu=$!
trap 'kill "$qemu" 2>/dev/null || true' EXIT

monitor() {
    python3 - "$@" <<'PY' || true
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.connect("monitor.sock")
for cmd in sys.argv[1:]:
    s.sendall(cmd.encode() + b"\n")
    time.sleep(0.3)
time.sleep(1)
s.close()
PY
}

minutes=${WIN_MINUTES:-35}
for ((m = 1; m <= minutes; m++)); do
    sleep 60
    kill -0 "$qemu" 2>/dev/null || { echo "QEMU stopped after $m minutes"; break; }
    # A picture every 5 minutes (the last one is kept as win-last.png too).
    if ((m % 5 == 0)); then
        monitor "screendump win-$(printf %02d "$m").png -f png"
        cp "win-$(printf %02d "$m").png" win-last.png 2>/dev/null || true
        echo "$m minutes"
    fi
done
if kill -0 "$qemu" 2>/dev/null; then
    say "Pressing the power button"
    monitor "screendump win-last.png -f png" "system_powerdown"
    for ((i = 0; i < 60; i++)); do
        kill -0 "$qemu" 2>/dev/null || break
        sleep 5
        # Windows asks nothing at the lock screen, but a second press helps a busy start.
        ((i == 24)) && monitor "system_powerdown"
    done
    if kill -0 "$qemu" 2>/dev/null; then
        echo "Windows did not shut down; stopping QEMU"
        monitor "quit"
        sleep 3
    fi
fi
wait "$qemu" 2>/dev/null || true
trap - EXIT

# --- 4. What Windows left on the disk -----------------------------------------------------
say "Checking the drive"
loop=$(sudo losetup --find --show --partscan --read-only os.img)
trap 'sudo umount mnt 2>/dev/null || true; sudo losetup -d "$loop" 2>/dev/null || true' EXIT
mkdir -p mnt
sudo udevadm settle || true
sudo mount -t ntfs-3g -o ro "${loop}p3" mnt
text() { sudo cat "$1" 2>/dev/null | tr -d '\000\r'; }
state=$(text mnt/Windows/Setup/State/State.ini | sed -n 's/^ImageState=//p')
echo "ImageState: ${state:-none}"
text mnt/Windows/Panther/UnattendGC/setupact.log > setupact.log || true
text mnt/Windows/Panther/setupact.log >> setupact.log || true
tail -n 15 setupact.log || true
sudo cp mnt/Windows/System32/config/SYSTEM system.hive
sudo chown "$(id -u)" system.hive
portable=$(hivexget system.hive 'ControlSet001\Control' PortableOperatingSystem 2>/dev/null || true)
san=$(hivexget system.hive 'ControlSet001\Services\partmgr\Parameters' SanPolicy 2>/dev/null || true)
echo "PortableOperatingSystem: ${portable:-missing}  SanPolicy: ${san:-missing}"

fail=0
case $state in
    IMAGE_STATE_COMPLETE) echo "PASS: Windows started from the drive and finished setting itself up" ;;
    IMAGE_STATE_SPECIALIZE_RESEAL_TO_OOBE | IMAGE_STATE_UNDEPLOYABLE)
        echo "FAIL: Windows started but setup did not finish in $minutes minutes ($state)"
        fail=1
        ;;
    *)
        echo "FAIL: Windows never ran setup (did the boot manager start it? see win-*.png)"
        fail=1
        ;;
esac
# Windows sets PortableOperatingSystem again at every start from how it was started: QEMU's
# USB stick doesn't count as a Windows To Go drive (setupact.log: "Portable = 0"), a real one
# does. So it is only reported here.
[[ $portable == 1 ]] || echo "note: PortableOperatingSystem is $portable after Windows ran (expected in QEMU)"
[[ $san == 4 ]] || { echo "FAIL: SanPolicy is not 4 (host disks offline)"; fail=1; }
exit "$fail"
