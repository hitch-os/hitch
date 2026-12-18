#!/bin/bash
# Build a Hitch image from an official ISO, treat it the way the writer treats a drive, and
# boot it in QEMU with UEFI firmware and Secure Boot on.
#
#   ci/boot-test.sh <hitch-build> <hitch-helper> [distro] [release] [flavour]
#   e.g. ci/boot-test.sh target/release/hitch-build target/release/hitch-helper ubuntu 24.04 desktop
#
#   distro   release (empty: newest)   flavour (empty: default)
#   ubuntu   24.04, 26.04, ...         live-server | desktop
#   mint     22.3, ...                 cinnamon | mate | xfce
#   zorin    18, ...                   Core | Lite | Education
#   pop      26.04, 24.04              generic | nvidia | intel (24.04 only)
#
# HITCH_ACCOUNT=ask presets no account ("Ask on first start"), as the app does: Ubuntu
# desktop's own first start must offer to create one; every other system gets `account=ask`
# and Hitch's own prompt (hitch-account), which this test answers over a second serial port
# (prompt.log), then checks the account exists before the login screen. Desktops also get a
# screenshot (first-start.png) of what the first start shows.
# HITCH_ACCOUNT=ask-screen is ask with Hitch's graphical account screen (hitch-setup) on tty1,
# as on a real PC: the test types into it through QEMU's keyboard and saves setup-screen.png.
#
# HITCH_TWIN=yes also writes a second drive from the same image (its own GUIDs, hostname
# hitch-twin) and plugs it in ahead of the stick, as when two Hitch drives sit in one PC.
# The stick must still start its own system, not the twin's (GRUB finds its root by filesystem
# UUID; systems with GRUB older than 2.12 still share the UUID and fail).
#
# BUILDER=vm builds in the builder VM (QEMU + Alpine, as on Windows) instead of natively;
# GUEST must then name a static (musl) hitch-build for inside the VM.
# BUILDER=rootless runs hitch-build without root (in a user namespace).
#
# Needs: root (via sudo) for the native build, KVM, qemu-system-x86, ovmf, openssl, curl, jq.
# Passes when the first boot logs that it set the hostname, pinned fstab, grew the root
# partition and created the account, with Secure Boot enabled.

set -euo pipefail

build_bin=$(realpath "$1")
helper_bin=$(realpath "$2")
probe_src=$(realpath "$(dirname "$0")/first-start-probe.sh")
repo_dir=$(realpath "$(dirname "$0")/..")
account=${HITCH_ACCOUNT:-preset}
screen=no
if [[ $account == ask-screen ]]; then
    account=ask
    screen=yes
fi
twin=${HITCH_TWIN:-no}
# HITCH_STAGE=image stops once os.img is ready (built, personalised, probe added);
# HITCH_STAGE=boot skips fetching and building and boots HITCH_DISK, a drive made from such
# images (ci/multiboot-test.sh: several systems on one drive).
stage=${HITCH_STAGE:-all}
host=${HITCH_HOSTNAME:-hitch-ci}
guest_bin=
# BUILDER=vm-offline: as vm, but the VM's tools come from a local repository fetched by the app's
# own code (its live test, `cargo test -p hitch-gui alpine_tools`), and the VM has no network.
if [[ ${BUILDER:-native} == vm* ]]; then
    guest_bin=$(realpath "${GUEST:?BUILDER=vm needs GUEST, a static hitch-build}")
fi
distro=${3:-ubuntu}
release=${4:-}
flavour=${5:-}
work=${WORK:-$PWD/boot-test}
timeout_s=${BOOT_TIMEOUT:-900}
# OVMF_DIR: where the UEFI firmware files are (default: Ubuntu's ovmf package); BOOT_MEM: MiB.
ovmf=${OVMF_DIR:-/usr/share/OVMF}

mkdir -p "$work"
cd "$work"

say() { printf '\n== %s\n' "$*"; }

# Optional: build in another language (HITCH_LANG=de_DE, HITCH_KEYBOARD=de).
lang_args=()
[[ -n ${HITCH_LANG:-} ]] && lang_args+=(--lang "$HITCH_LANG")
[[ -n ${HITCH_KEYBOARD:-} ]] && lang_args+=(--keyboard "$HITCH_KEYBOARD")

# Newest version directory listed in an index page, e.g. "22.3/".
newest_dir() {
    curl -fsSL "$1" | grep -oE 'href="[0-9][0-9.]*/"' | grep -oE '[0-9][0-9.]*[0-9]|[0-9]+' | sort -V | tail -n1
}

# --- 1. The official ISO, checked against the distro's published checksums --------------
# Sets release/flavour defaults, then finds the ISO and its checksum list (network).
pick_iso() {
    case $distro in
        ubuntu)
            release=${release:-24.04} flavour=${flavour:-live-server}
            base="https://releases.ubuntu.com/$release"
            curl -fsSL "$base/SHA256SUMS" -o SUMS
            iso=$(grep -oE "ubuntu-$release(\.[0-9]+)?-$flavour-amd64\.iso" SUMS | sort -V | tail -n1)
            ;;
        kubuntu | xubuntu | lubuntu | ubuntu-mate | ubuntu-budgie | ubuntustudio | ubuntu-unity | \
            ubuntucinnamon | edubuntu | ubuntukylin)
            # Ubuntu's official flavours: same ISO layout, on cdimage.ubuntu.com.
            default=26.04
            [[ $distro == ubuntu-mate ]] && default=24.04 # MATE has no 26.04
            release=${release:-$default} flavour=${flavour:-desktop}
            base="https://cdimage.ubuntu.com/$distro/releases/$release/release"
            curl -fsSL "$base/SHA256SUMS" -o SUMS
            # (|| true: no match must reach the "no ISO listed" message, not stop set -e here.)
            iso=$(grep -oE "$distro-$release(\.[0-9]+)?-$flavour-amd64\.iso" SUMS | sort -V | tail -n1 || true)
            # Ubuntu Studio 24.04 named its desktop ISO "dvd".
            [[ -z $iso && $flavour == desktop ]] &&
                iso=$(grep -oE "$distro-$release(\.[0-9]+)?-dvd-amd64\.iso" SUMS | sort -V | tail -n1 || true)
            ;;
        mint)
            root=https://mirrors.kernel.org/linuxmint/stable
            release=${release:-$(newest_dir "$root/")} flavour=${flavour:-cinnamon}
            base="$root/$release"
            curl -fsSL "$base/sha256sum.txt" -o SUMS
            iso=$(grep -oE "linuxmint-$release-$flavour-64bit\.iso" SUMS | head -n1)
            ;;
        zorin)
            root=https://mirrors.edge.kernel.org/zorinos-isos
            release=${release:-$(newest_dir "$root/")} flavour=${flavour:-Core}
            base="$root/$release"
            curl -fsSL "$base/SHA256SUMS.txt" -o SUMS
            iso=$(grep -oE "Zorin-OS-$release(\.[0-9]+)*-$flavour-64-bit(-r[0-9]+)?\.iso" SUMS |
                sort -V | tail -n1)
            ;;
        pop)
            release=${release:-24.04} flavour=${flavour:-generic}
            curl -fsSL "https://api.pop-os.org/builds/$release/$flavour" -o build.json
            url=$(jq -r .url build.json)
            iso=${url##*/} base=${url%/*}
            printf '%s  %s\n' "$(jq -r .sha_sum build.json)" "$iso" > SUMS
            ;;
        debian)
            release=${release:-current} flavour=${flavour:-gnome}
            base="https://cdimage.debian.org/debian-cd/current-live/amd64/iso-hybrid"
            curl -fsSL "$base/SHA256SUMS" -o SUMS
            iso=$(grep -oE "debian-live-[0-9.]+-amd64-$flavour\.iso" SUMS | sort -V | tail -n1)
            ;;
        lmde)
            release=${release:-7} flavour=${flavour:-cinnamon}
            base="https://mirrors.kernel.org/linuxmint/debian"
            curl -fsSL "$base/sha256sum.txt" -o SUMS
            iso=$(grep -oE "lmde-$release-$flavour-64bit\.iso" SUMS | sort -V | tail -n1)
            ;;
        kali)
            release=${release:-current} flavour=${flavour:-live}
            base="https://cdimage.kali.org/current"
            curl -fsSL "$base/SHA256SUMS" -o SUMS
            iso=$(grep -oE "kali-linux-[0-9.a-z]+-$flavour-amd64\.iso" SUMS | sort -V | tail -n1)
            torrent="$base/$iso.torrent"
            ;;
        fedora)
            release=${release:-45} flavour=${flavour:-Workstation}
            # Support Workstation, KDE, Spins (Xfce, Cinnamon, COSMIC, ...), and all Labs.
            case $flavour in
                Workstation) dir="fedora/linux/releases/$release/Workstation/x86_64/iso"; prefix="Fedora-Workstation-Live-$release-" ;;
                KDE)         dir="fedora/linux/releases/$release/KDE/x86_64/iso"; prefix="Fedora-KDE-Desktop-Live-$release-" ;;
                Security | Design_suite | Games | Jam_KDE | Scientific_KDE | Astronomy_KDE | Python-Classroom | Robotics)
                             dir="alt/releases/$release/Labs/x86_64/iso"; prefix="Fedora-$flavour-Live-$release-" ;;
                *)           dir="fedora/linux/releases/$release/Spins/x86_64/iso"; prefix="Fedora-$flavour-Live-$release-" ;;
            esac
            # Fedora's AWS CloudFront mirror is fast and reliable on GitHub Actions runners.
            base="https://d2lzkl7pfhq30w.cloudfront.net/pub/$dir"
            sums_file=$(curl -fsSL "$base/" | grep -oE 'Fedora-[A-Za-z0-9._-]+-CHECKSUM' | head -n1)
            curl -fsSL "$base/$sums_file" -o SUMS
            iso=$(grep -oE "${prefix}[0-9.]+\.x86_64\.iso" SUMS | sort -V | tail -n1)
            # Convert BSD-style `SHA256 (file) = hash` to GNU `hash  file` for sha256sum -c.
            awk -F'[()= ]+' '/^SHA256 \(/ { print $3 "  " $2 }' SUMS > SUMS.gnu && mv SUMS.gnu SUMS
            ;;
        opensuse)
            flavour=${flavour:-KDE}
            case "$flavour" in
                leap-kde|Leap-KDE)
                    base="https://download.opensuse.org/distribution/leap/16.0/appliances"
                    curl -fsSL "$base/Leap-16.0-OEM.x86_64-KDE.raw.xz.sha256" -o SUMS
                    iso=$(awk '{ print $2; exit }' SUMS)
                    ;;
                leap-gnome|Leap-GNOME)
                    base="https://download.opensuse.org/distribution/leap/16.0/appliances"
                    curl -fsSL "$base/Leap-16.0-OEM.x86_64-GNOME.raw.xz.sha256" -o SUMS
                    iso=$(awk '{ print $2; exit }' SUMS)
                    ;;
                *)
                    base="https://download.opensuse.org/tumbleweed/iso"
                    curl -fsSL "$base/openSUSE-Tumbleweed-${flavour}-Live-x86_64-Current.iso.sha256" -o SUMS
                    iso=$(awk '{ print $2; exit }' SUMS)
                    ;;
            esac
            ;;
        arch|cachyos)
            flavour=${flavour:-kde}
            base="https://geo.mirror.pkgbuild.com/iso/latest"
            curl -fsSL "$base/sha256sums.txt" -o SUMS
            iso="archlinux-bootstrap-x86_64.tar.zst"
            ;;
        fedora-atomic|bazzite|nixos)
            iso=""
            ;;
        *) echo "unknown distro $distro"; exit 2 ;;
    esac
}
# The boot stage boots a drive built earlier: only the defaults matter, so a flaky network
# (the lab's) must not stop it. (|| disables set -e inside the function.)
if [[ $stage == boot ]]; then
    pick_iso >/dev/null 2>&1 || true
else
    pick_iso
fi
if [[ $stage != boot && $distro != fedora-atomic && $distro != bazzite && $distro != nixos ]]; then
say "Fetching $distro $release $flavour"
[[ -n $iso ]] || { echo "no $flavour ISO listed for $distro $release"; exit 1; }
if [[ ! -f $iso ]]; then
    if [[ -n ${torrent:-} ]]; then
        curl -fsSL "$torrent" -o "$iso.torrent"
        aria2c --seed-time=0 --summary-interval=30 --file-allocation=none "$iso.torrent"
    else
        # Mirrors drop connections now and then: retry, carrying on from where it stopped.
        for try in 1 2 3 4 5; do
            curl -fL --http1.1 --retry 5 --retry-all-errors -C - -o "$iso.part" "$base/$iso" && break
            echo "download attempt $try failed"
            [[ $try == 5 ]] && exit 1
            sleep 20
        done
        mv "$iso.part" "$iso"
    fi
fi
grep -E " \*?$iso\$" SUMS | sha256sum -c -
fi

# Whose first start can make the first account itself (catalog: setup_creates_account).
system_setup=no
[[ $distro == ubuntu && $flavour == desktop ]] && system_setup=yes

if [[ $stage != boot ]]; then

# --- 2. Build ----------------------------------------------------------------------------
direct=${HITCH_DIRECT:-no}
build_out="os.img"
direct_loop=""
if [[ $direct == yes ]]; then
    say "Preparing 32 GiB loopback block device for direct-to-drive test"
    truncate -s 32G os.img
    direct_loop=$(sudo losetup --find --show --partscan os.img)
    build_out="$direct_loop"
fi
build_subcmd=ubuntu
[[ $distro == debian || $distro == kali || $distro == lmde ]] && build_subcmd=debian
[[ $distro == fedora ]] && build_subcmd=fedora
[[ $distro == opensuse ]] && build_subcmd=opensuse
extra_build_args=()
if [[ $distro == arch || $distro == cachyos ]]; then
    build_subcmd=arch
    case "$distro:$flavour" in
        arch:kde)    extra_build_args=(--source arch-linux) ;;
        cachyos:kde) extra_build_args=(--source cachyos) ;;
        *)           extra_build_args=(--source "$distro-$flavour") ;;
    esac
fi
# Atomic and NixOS pull an image: in the VM too (builder=vm), as on Windows.
pull_source=""
if [[ $distro == nixos && ${BUILDER:-native} == vm* ]]; then
    ver=${release:-26.05}
    case "${flavour:-gnome}" in
        gnome|default|"") pull_source="nixos@${ver}" ;;
        *)                pull_source="nixos-${flavour}@${ver}" ;;
    esac
    build_subcmd=nixos
elif [[ ($distro == fedora-atomic || $distro == bazzite) && ${BUILDER:-native} == vm* ]]; then
    if [[ $distro == fedora-atomic ]]; then
        pull_source="fedora-${flavour:-silverblue}@${release:-44}"
    else
        case "${flavour:-kde}" in
            kde|default|"") pull_source="bazzite" ;;
            *)              pull_source="bazzite-${flavour}" ;;
        esac
    fi
    build_subcmd=atomic
fi
# The tools the app fetches for this builder (podman for these).
[[ -n $pull_source ]] && export HITCH_VM_BUILDER=$build_subcmd
if [[ $distro == nixos && -z $pull_source ]]; then
    ver=${release:-26.05}
    case "${flavour:-gnome}" in
        gnome|default|"") nix_source="nixos@${ver}" ;;
        *)                nix_source="nixos-${flavour}@${ver}" ;;
    esac
    say "Building $build_out for NixOS ($nix_source)"
    sudo "$build_bin" nixos --source "$nix_source" --out "$build_out" --force \
        --kernel-arg console=ttyS0,115200 "${lang_args[@]}" | tee build.log
    grep -q '"event":"done"' build.log
elif [[ ($distro == fedora-atomic || $distro == bazzite) && -z $pull_source ]]; then
    if [[ $distro == fedora-atomic ]]; then
        ver=${release:-44}
        flav=${flavour:-silverblue}
        atomic_source="fedora-${flav}@${ver}"
    else
        case "${flavour:-kde}" in
            kde|default|"") atomic_source="bazzite" ;;
            *)              atomic_source="bazzite-${flavour}" ;;
        esac
    fi
    say "Building $build_out from bootc OCI image ($atomic_source)"
    sudo "$build_bin" atomic --source "$atomic_source" --out "$build_out" --force \
        --kernel-arg console=ttyS0,115200 "${lang_args[@]}" | tee build.log
    grep -q '"event":"done"' build.log
elif [[ ${BUILDER:-native} == vm* ]]; then
    say "Fetching Alpine's virt ISO for the builder VM"
    alpine=https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64
    curl -fsSL "$alpine/latest-releases.yaml" -o alpine.yaml
    read -r alpine_iso alpine_sum < <(awk '
        /flavor:/ { virt = ($2 == "alpine-virt") }
        virt && /file:/ { f = $2 }
        virt && /sha256:/ { print f, $2; exit }' alpine.yaml)
    [[ -f $alpine_iso ]] || curl -fL --retry 3 -o "$alpine_iso" "$alpine/$alpine_iso"
    echo "$alpine_sum  $alpine_iso" | sha256sum -c -
    # As the app does: it fetches the VM's tools into a local repository first. vm-offline
    # also cuts the VM off from the network.
    say "Fetching the builder VM's tools as the app does"
    (cd "$repo_dir" && HITCH_ALPINE_ISO=$alpine_iso HITCH_OFFLINE_OUT=$work/offline \
        cargo test -q -p hitch-gui alpine_tools -- --ignored --nocapture)
    branch=v$(sed -E 's/^alpine-virt-([0-9]+)\.([0-9]+).*/\1.\2/' <<<"$alpine_iso")
    vm_net=(--apk-repo "$work/offline/apk/$branch")
    [[ $BUILDER == vm-offline ]] && vm_net+=(--no-network)
    if [[ -n $pull_source ]]; then
        say "Building os.img from $pull_source in the builder VM ($build_subcmd)"
        vm_input=(--source "$pull_source")
    else
        say "Building os.img from $iso in the builder VM ($build_subcmd)"
        vm_input=(--iso "$iso")
    fi
    "$build_bin" vm --builder "$build_subcmd" --alpine-iso "$alpine_iso" --guest "$guest_bin" "${vm_input[@]}" \
        "${vm_net[@]}" --out os.img --force --kernel-arg console=ttyS0,115200 "${extra_build_args[@]}" "${lang_args[@]}" | tee build.log
    grep -q '"event":"done"' build.log
    grep -q 'installing tools from the copy the app fetched' build.log ||
        { echo "the build VM did not use the tools the app fetched" >&2; exit 1; }
elif [[ ${BUILDER:-native} == rootless ]]; then
    say "Building os.img from $iso without root ($build_subcmd)"
    "$build_bin" "$build_subcmd" --iso "$iso" --out os.img --force \
        --kernel-arg console=ttyS0,115200 "${extra_build_args[@]}" "${lang_args[@]}" | tee build.log
    grep -q '"event":"done"' build.log
else
    say "Building $build_out from $iso ($build_subcmd)"
    sudo "$build_bin" "$build_subcmd" --iso "$iso" --out "$build_out" --force \
        --kernel-arg console=ttyS0,115200 "${extra_build_args[@]}" "${lang_args[@]}" | tee build.log
    grep -q '"event":"done"' build.log
fi
if [[ -n $direct_loop ]]; then
    sudo losetup -d "$direct_loop"
fi
sudo chown "$(id -u):$(id -g)" os.img

# --- 3. What the writer does to each drive, with the helper's own code -----------------
say "New GPT GUIDs and a first-boot config (hitch-helper personalize), a bigger drive"
if [[ $twin == yes ]]; then
    # A second drive written from the same image, as the app writes several at once.
    cp --sparse=always os.img twin.img
    printf '%s\n' "hostname=hitch-twin" "username=twin" \
        "password_hash=$(openssl passwd -6 twin)" > twin.conf
    "$helper_bin" personalize --image-file twin.img --firstboot twin.conf > twin-personalize.log
fi
hash=$(openssl passwd -6 'hitch-ci-password')
if [[ $account == ask && $system_setup == yes ]]; then
    printf '%s\n' "hostname=$host" "timezone=Asia/Dhaka" > firstboot.conf
elif [[ $account == ask ]]; then
    printf '%s\n' "hostname=$host" "timezone=Asia/Dhaka" "account=ask" > firstboot.conf
else
    printf '%s\n' "hostname=$host" "timezone=Asia/Dhaka" "username=ci" "password_hash=$hash" "admin=yes" \
        "force_password_change=yes" "full_name=Hitch CI" > firstboot.conf
fi
if [[ ${HITCH_THIS_PC:-no} == yes ]]; then
    printf '%s\n' "boot_label=Hitch CI" >> firstboot.conf
fi
"$helper_bin" personalize --image-file os.img --firstboot firstboot.conf | tee personalize.log
grep -q '"event":"personalized"' personalize.log

# Test image only: a service that reports, once the login screen is up, what the first
# start shows (ci/first-start-probe.sh).
say "Adding the first-start probe (test image only)"
loop=$(sudo losetup --find --show --partscan os.img)
mkdir -p mnt
root_part=""
for p in "${loop}p"*; do
    if [[ $(sudo blkid -o value -s LABEL "$p" 2>/dev/null) == hitch-root ]]; then
        root_part=$p
        break
    fi
done
root_part=${root_part:-${loop}p2}
sudo mount "$root_part" mnt
probe_root=mnt
probe_bin_host=mnt/usr/lib/hitch/ci-first-start-probe
probe_bin_guest=/usr/lib/hitch/ci-first-start-probe
probe_unit_dir="$probe_root/etc/systemd/system"
if [[ -d mnt/ostree/deploy ]]; then
    deploy_dir=$(echo mnt/ostree/deploy/*/deploy/*.0 | awk '{print $1}')
    stateroot_dir=${deploy_dir%/deploy/*}
    probe_root=$deploy_dir
    probe_unit_dir="$probe_root/etc/systemd/system"
    probe_bin_host=$stateroot_dir/var/usrlocal/libexec/hitch/ci-first-start-probe
    probe_bin_guest=/usr/local/libexec/hitch/ci-first-start-probe
elif [[ -f mnt/etc/NIXOS ]]; then
    # NixOS's stage-2 activation symlinks /etc/systemd/system to the read-only Nix store.
    # /etc/systemd/system.control is systemd's highest-priority persistent unit directory
    # and is untouched by NixOS's setup-etc.pl.
    probe_unit_dir="$probe_root/etc/systemd/system.control"
    probe_bin_host=mnt/var/lib/hitch/bin/ci-first-start-probe
    probe_bin_guest="/run/current-system/sw/bin/bash /var/lib/hitch/bin/ci-first-start-probe"
fi
sudo install -D -m 755 "$probe_src" "$probe_bin_host"
sudo mkdir -p "$probe_unit_dir"
sudo tee "$probe_unit_dir/hitch-ci-probe.service" >/dev/null <<UNIT
[Unit]
Description=Hitch boot test: what the first start shows
After=hitch-firstboot.service display-manager.service

[Service]
Type=oneshot
Environment="PATH=/run/current-system/sw/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
ExecStart=$probe_bin_guest
StandardOutput=journal+console

[Install]
WantedBy=graphical.target
UNIT
sudo mkdir -p "$probe_unit_dir/graphical.target.wants"
sudo ln -sf "${probe_unit_dir#"$probe_root"}/hitch-ci-probe.service" \
    "$probe_unit_dir/graphical.target.wants/hitch-ci-probe.service"
# Hitch's account prompt on the second serial port, where this test can answer it; with
# ask-screen it stays on tty1 (graphical) and only its messages go to the serial console.
sudo mkdir -p "$probe_unit_dir/hitch-account.service.d"
if [[ $screen == yes ]]; then
    printf '[Service]\nStandardError=journal+console\n'
else
    printf '[Service]\nTTYPath=/dev/ttyS1\n'
fi | sudo tee "$probe_unit_dir/hitch-account.service.d/ci.conf" >/dev/null
if [[ -f "$probe_root/etc/selinux/config" ]]; then
    if [[ -d mnt/ostree/deploy ]]; then
        sudo mount --bind "$stateroot_dir/var" "$probe_root/var"
    fi
    sudo chroot "$probe_root" setfiles -F /etc/selinux/targeted/contexts/files/file_contexts \
        /etc/systemd/system/hitch-ci-probe.service \
        /etc/systemd/system/graphical.target.wants/hitch-ci-probe.service \
        /etc/systemd/system/hitch-account.service.d >/dev/null 2>&1 || true
    sudo chroot "$probe_root" chcon system_u:object_r:bin_t:s0 "$probe_bin_guest" >/dev/null 2>&1 || true
    if [[ -d mnt/ostree/deploy ]]; then
        sudo umount "$probe_root/var"
    fi
fi
sudo umount mnt
sudo losetup -d "$loop"

if [[ $twin == yes ]]; then
    # What GRUB will see on each drive: the roots' filesystem UUIDs, and the UUIDs the
    # ESPs' grub.cfg files search for.
    for img in os.img twin.img; do
        l=$(sudo losetup --find --show --partscan "$img")
        rp=""
        for p in "${l}p"*; do
            if [[ $(sudo blkid -o value -s LABEL "$p" 2>/dev/null) == hitch-root ]]; then
                rp=$p
                break
            fi
        done
        rp=${rp:-${l}p2}
        say "$img root: $(sudo blkid -o value -s UUID "$rp")"
        sudo mount -o ro "${l}p1" mnt
        sudo grep -rH -e search -e prefix -e configfile mnt/EFI --include=grub.cfg 2>/dev/null || true
        sudo grep -rH -e linux -e options mnt/loader/entries --include='*.conf' 2>/dev/null || true
        sudo umount mnt
        sudo losetup -d "$l"
    done
fi

if [[ $stage == image ]]; then
    say "os.img is ready"
    exit 0
fi

# The drive is bigger than the image: the backup GPT is no longer at the end.
truncate -s +2G os.img

# HITCH_VDISK=qcow2|vhdx|vmdk|vdi: the app's "Save as a virtual disk" converts the personalised
# image with qemu-img, as here; the test then boots that file instead.
vdisk=${HITCH_VDISK:-no}
stick_file=os.img
stick_format=raw
if [[ $vdisk != no ]]; then
    say "Saving as a $vdisk virtual disk (qemu-img convert, as the app does)"
    vdisk_opts=()
    [[ $vdisk == vhdx ]] && vdisk_opts=(-o subformat=dynamic)
    qemu-img convert -O "$vdisk" "${vdisk_opts[@]}" os.img "os.$vdisk"
    qemu-img info "os.$vdisk"
    stick_file=os.$vdisk
    stick_format=$vdisk
fi

else
    stick_file=$(realpath "${HITCH_DISK:?HITCH_STAGE=boot needs HITCH_DISK}")
    stick_format=raw
fi

# --- 4. Boot from the removable path, as a USB stick, Secure Boot on --------------------
# (Systems without a signed bootloader, like Pop!_OS, boot with Secure Boot off.)
if grep -qE 'no signed bootloader|Secure Boot off' build.log; then
    secure_boot=off
    code=$ovmf/OVMF_CODE_4M.fd
    cp "$ovmf/OVMF_VARS_4M.fd" vars.fd
else
    secure_boot=on
    code=$ovmf/OVMF_CODE_4M.secboot.fd
    cp "$ovmf/OVMF_VARS_4M.ms.fd" vars.fd
fi
say "Booting"
: > serial.log
# The twin drive comes first on the PCI bus (so GRUB numbers it first); the firmware still
# starts the stick (bootindex).
twin_args=()
if [[ $twin == yes ]]; then
    twin_args=(-drive 'if=none,id=twin,format=raw,file=twin.img' -device 'virtio-blk-pci,drive=twin')
fi
qemu-system-x86_64 \
    -machine q35,smm=on -accel kvm -cpu host -m "${BOOT_MEM:-3072}" -smp 2 \
    -global driver=cfi.pflash01,property=secure,value=on \
    -drive if=pflash,format=raw,unit=0,readonly=on,file="$code" \
    -drive if=pflash,format=raw,unit=1,file=vars.fd \
    "${twin_args[@]}" \
    -device qemu-xhci \
    -drive "if=none,id=stick,format=$stick_format,file=$stick_file" \
    -device usb-storage,drive=stick,removable=on,bootindex=0 \
    -nic user,model=virtio-net-pci \
    -vga std -display none -monitor unix:monitor.sock,server,nowait -serial file:serial.log \
    -chardev socket,id=prompt,path=prompt.sock,server=on,wait=off -serial chardev:prompt &
qemu=$!
trap 'kill "$qemu" 2>/dev/null || true' EXIT

# Answer Hitch's account prompt like a person would (only asked with account=ask).
: > prompt.log
python3 - <<'PY' &
import os, socket, time
for _ in range(100):
    if os.path.exists("prompt.sock"):
        break
    time.sleep(0.2)
s = socket.socket(socket.AF_UNIX)
s.connect("prompt.sock")
answers = [(b"Your name: ", b"Hitch CI"), (b"Username [", b"ci"),
           (b"Password: ", b"hitch-ci-password"), (b"Password again: ", b"hitch-ci-password")]
seen = b""
with open("prompt.log", "ab", buffering=0) as log:
    while True:
        data = s.recv(4096)
        if not data:
            break
        log.write(data)
        seen += data
        if answers and answers[0][0] in seen:
            seen = seen[seen.index(answers[0][0]) + len(answers[0][0]):]
            time.sleep(0.5)
            s.sendall(answers.pop(0)[1] + b"\r")
        # The prompt's last line (stopping at "Created the account" cut off the name).
        if b"Starting the desktop" in seen:
            break
PY

result=timeout
for ((i = 0; i < timeout_s; i += 5)); do
    sleep 5
    if grep -q 'hitch-firstboot: done' serial.log; then result=finished; break; fi
    if grep -qE 'Kernel panic|error: (no such|file .* not found)|Security Violation' serial.log; then
        result=failed
        break
    fi
    kill -0 "$qemu" 2>/dev/null || { result=exited; break; }
done
# ask-screen: fill in Hitch's graphical account screen with QEMU's keyboard, as a person would.
monitor() {
    python3 - "$@" <<'PY' || true
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.connect("monitor.sock")
for cmd in sys.argv[1:]:
    s.sendall(cmd.encode() + b"\n")
    time.sleep(0.15)
time.sleep(2)
s.close()
PY
}
type_keys() {
    local text=$1 keys=() c i
    for ((i = 0; i < ${#text}; i++)); do
        c=${text:i:1}
        case $c in
            -) keys+=("sendkey minus") ;;
            ' ') keys+=("sendkey spc") ;;
            '(') keys+=("sendkey shift-9") ;;
            ')') keys+=("sendkey shift-0") ;;
            '$') keys+=("sendkey shift-4") ;;
            /) keys+=("sendkey slash") ;;
            ,) keys+=("sendkey comma") ;;
            .) keys+=("sendkey dot") ;;
            =) keys+=("sendkey equal") ;;
            [A-Z]) keys+=("sendkey shift-${c,,}") ;;
            *) keys+=("sendkey $c") ;;
        esac
    done
    monitor "${keys[@]}"
}
if [[ $result == finished && $screen == yes ]]; then
    for ((i = 0; i < 180; i += 3)); do
        grep -qE 'hitch-setup: drawing on|graphical setup unavailable|Your name: ' serial.log && break
        kill -0 "$qemu" 2>/dev/null || break
        sleep 3
    done
    sleep 5
    monitor "screendump setup-screen.png -f png"
    [[ -f setup-screen.png ]] && echo "screenshot: setup-screen.png"
    # Name, then Tab past Username (suggested: ci) and Computer name to Password.
    type_keys ci
    monitor "sendkey tab" "sendkey tab" "sendkey tab"
    type_keys hitch-ci-password
    monitor "sendkey tab"
    type_keys hitch-ci-password
    monitor "screendump setup-filled.png -f png" "sendkey ret"
    for ((i = 0; i < 60; i += 3)); do
        grep -q 'hitch-setup: created the account' serial.log && break
        sleep 3
    done
fi
# Desktops: wait for the probe's report on the first start, then take a screenshot.
# Servers with account=ask: wait for Hitch's account prompt to finish creating the account.
if [[ $result == finished && $flavour != *server* ]]; then
    for ((i = 0; i < 360; i += 5)); do
        grep -q 'hitch-ci: probe done' serial.log && break
        kill -0 "$qemu" 2>/dev/null || break
        sleep 5
    done
    python3 - <<'PY' || true
import socket, time
s = socket.socket(socket.AF_UNIX)
s.connect("monitor.sock")
s.sendall(b"screendump first-start.png -f png\n")
time.sleep(3)
s.close()
PY
    sleep 2
    [[ -f first-start.png ]] && echo "screenshot: first-start.png"
elif [[ $result == finished && $account == ask ]]; then
    for ((i = 0; i < 120; i += 3)); do
        grep -q 'Created the account ci' prompt.log && break
        kill -0 "$qemu" 2>/dev/null || break
        sleep 3
    done
fi
[[ $result == failed ]] && sleep 5
# Stopped at GRUB's prompt: ask it what it sees, for the log.
if [[ $result != finished ]] && kill -0 "$qemu" 2>/dev/null && grep -q 'grub>' serial.log; then
    # shellcheck disable=SC2016  # GRUB's variables, typed into GRUB
    for cmd in 'set pager=0' 'echo cmdpath=$cmdpath prefix=$prefix root=$root' 'ls' \
        'ls ($root)/' 'ls ($root)/EFI/' 'ls ($root)/EFI/BOOT/' 'ls ($root)/EFI/ubuntu/'; do
        type_keys "$cmd"
        monitor "sendkey ret"
    done
    sleep 3
fi
if [[ $result != finished ]] && kill -0 "$qemu" 2>/dev/null; then
    monitor "screendump fail.png -f png"
    [[ -f fail.png ]] && echo "screenshot: fail.png"
fi
sleep 5
kill "$qemu" 2>/dev/null || true

# --- 5. Verdict --------------------------------------------------------------------------
say "Result: $result"
fail=0
expect() {
    if grep -qE "$1" serial.log; then echo "ok:   $2"; else echo "FAIL: $2"; fail=1; fi
}
expect "hitch-firstboot: Secure Boot is $secure_boot" "Secure Boot was $secure_boot"
expect "hitch-firstboot: setting hostname to $host" "hostname from firstboot.conf"
if [[ $twin == yes ]]; then
    if grep -q 'setting hostname to hitch-twin' serial.log; then
        echo "FAIL: the stick started the other drive's system"; fail=1
    else
        echo "ok:   the stick started its own system with another Hitch drive plugged in"
    fi
fi
expect 'hitch-firstboot: time zone Asia/Dhaka' "time zone from firstboot.conf"
expect "hitch-firstboot: fstab now uses this drive's PARTUUIDs" "fstab pinned to the new GUIDs"
expect 'hitch-firstboot: growing ' "root partition grown"
if [[ $account == ask && $system_setup == yes ]]; then
    expect "hitch-firstboot: no account preset" "no account preset"
    expect 'hitch-ci: first-account setup running' "the first start offers to create the account"
elif [[ $account == ask ]]; then
    expect "hitch-firstboot: no account preset; asking for it before the login screen" \
        "no account preset, Hitch asks"
    if [[ $screen == yes ]]; then
        expect 'hitch-setup: drawing on ' "Hitch's graphical account screen opened"
        expect 'hitch-setup: created the account ci' "the graphical screen created the account"
    elif grep -q 'Created the account ci' prompt.log; then
        echo "ok:   Hitch's prompt created the account"
    else
        echo "FAIL: Hitch's prompt created the account"; fail=1
        say "Account prompt (prompt.log)"; cat -v prompt.log | tail -n 30
    fi
    if [[ $flavour != *server* ]]; then
        expect 'hitch-ci: accounts: ci' "the account exists at the login screen"
        expect 'hitch-ci: password ci P ' "it has a password"
    fi
else
    expect 'hitch-firstboot: creating user ci' "account created"
fi
expect 'hitch-firstboot: removing .*firstboot.conf' "config with the hash removed"
expect 'hitch-firstboot: (keeping the machine-id|creating a new machine-id)' "machine-id handled"
if [[ ${HITCH_THIS_PC:-no} == yes ]]; then
    expect "hitch-firstboot: registered UEFI boot entry 'Hitch CI'" "UEFI NVRAM boot entry registered"
    expect 'hitch-ci: efiboot: .*Hitch CI' "UEFI NVRAM entry visible in efibootmgr"
fi
if [[ -n ${HITCH_LANG:-} ]]; then
    expect "hitch-firstboot: language ${HITCH_LANG}.UTF-8, keyboard ${HITCH_KEYBOARD:-}" \
        "language ${HITCH_LANG}, keyboard ${HITCH_KEYBOARD:-}"
fi
if grep -q "cannot remove '/etc/machine-id'" serial.log; then
    echo "FAIL: machine-id could not be replaced"
    fail=1
fi
[[ $result == finished ]] || fail=1
if [[ $fail -ne 0 ]]; then
    say "Last 80 lines of the serial console"
    tail -n 80 serial.log
fi
exit $fail
