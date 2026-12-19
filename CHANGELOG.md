# Changelog

All notable changes to Hitch are documented in this file.

## [Unreleased]

## [0.2.4] - 2026-12-20

### Added
- **Keep what's on a drive and add a system next to it.** On the Drives screen, "Keep it" (one
  GPT drive that already holds partitions) puts the new system in the drive's free space, with a
  start menu to pick a system at boot. Nothing already on the drive is erased.
- When there isn't enough free space, Hitch can make room by shrinking the partition before it:
  Windows (NTFS) from both Windows and Linux, and ext4 or btrfs from Linux. Drag the handle on the
  drive bar to choose the new system's size. The partition keeps what it uses plus at least 4 GB.
  Its file system is checked first, and Hitch stops and changes nothing if it has errors (or, for
  Windows, if it is hibernated or uses Fast Startup).
- On an internal drive in "This PC only" mode, the start menu gets its own entry in the PC's
  boot menu.

### Fixed
- Text could turn into symbols after the app had been open a while (release builds). iced's text
  renderer could overwrite cached letters when its glyph atlas grew; the atlas is now copied on
  the GPU instead (`vendor/cryoglyph`, one change).
- Cancel didn't stop the job: the download, build or drive write went on in the background, and
  its messages could show up on the next job's screen. Cancel now stops it, including the helper
  that writes the drive.
- A system's first start no longer mounts or checks another system's EFI partition when several
  Hitch systems (or two Hitch drives) are in one PC.

## [0.2.3] - 2026-12-18

### Changed
- Linux Mint and LMDE downloads come from Mint's own server (`pub.linuxmint.io`), with
  kernel.org's mirror as a second address when it can't be reached. Either way the checksum list
  must carry Mint's signature, and the ISO is fetched from the server that answered.
- Second download addresses for Ubuntu and Debian (kernel.org's mirror; the list must still carry
  the distro's signature), Kali's checksum list (the Berkeley OCF mirror, signature checked),
  Arch Linux and CachyOS (kernel.org) and openSUSE (its own origin server,
  `downloadcontent.opensuse.org`, behind the usual redirector).

## [0.2.2] - 2026-12-18

### Added
- "Download for me" on Kali Linux. Kali hands out its live ISO only over BitTorrent, so Hitch
  downloads it that way (librqbit). The `.torrent` must match the SHA-256 in Kali's checksum
  list, whose signature is checked against Kali's key, and the finished ISO must match its own.
  Pieces are shared with other downloaders only until the ISO is complete. A half-done download
  is picked up again next time; if nobody shares the ISO for three minutes, Hitch says so and
  "Use my ISO" is there instead.

### Fixed
- "Download for me" on Fedora 45 fetched the left-over Beta address (`releases/test/45_Beta/`,
  gone since the release) instead of the final one.
- The release check asks each distro's list once instead of once per release. On a slow link
  Fedora's list timed out and releases without an ISO (Fedora 45 Robotics) were offered anyway.
- Fedora downloads: when the mirror Fedora's redirector picks doesn't have the ISO yet, Hitch
  tries Fedora's own server (`dl.fedoraproject.org`) instead of failing.
- Debian/Ubuntu: installing `hitch-os` over a 0.2.0 release candidate (still called `hitch`)
  stopped on `/usr/bin/hitch-build`; the package now replaces those too.

## [0.2.1] - 2026-12-17

### Fixed
- System screen: the SELECTED panel fits any window width. In a narrow window the edition and
  release pickers sit above the source buttons instead of overlapping them, and the "drop an ISO"
  box shows only where it fits on one line instead of wrapping word by word.

### Changed
- Choosing or dropping a Windows install ISO switches to the Windows To Go tab and lists the
  ISO's editions (told by the disc's volume label, nothing is mounted for it). A Linux ISO
  switches back to the Linux tab.

## [0.2.0] - 2026-12-17

### Added
- **Save as a virtual disk:** on the Drives screen, save the system as a `.vmdk` (VMware,
  VirtualBox, QEMU), `.vhdx` (Hyper-V), `.vdi` (VirtualBox), `.qcow2`, `.vhd` or raw `.img` file,
  with its own disk IDs, account and first-start settings. No typed confirmation, since nothing
  is erased. Hitch checks the free space first, and the progress bar shows the conversion.
  Windows releases bundle `qemu-img`.
- **Copy a disk image:** copy an existing `.img`, `.raw`, `.vhdx`, `.vhd`, `.qcow2`, `.vmdk` or
  `.vdi` exactly onto drives or into other virtual disk formats (System screen, or drop the file
  on it).
- **Live catalog:** the list of systems is published signed (Hitch's release key) and fetched
  on start, so new releases and fixes reach the app without a new version.
- **Signed updates:** every release's `SHA256SUMS` is signed with Hitch's post-quantum minisign 2
  key (SLH-DSA); the updater refuses updates without a valid signature. Updates download over up
  to four connections, into an `updates` folder next to the app, and are deleted once applied.
- **Offline builds on Windows:** "Get ready for offline use" keeps Alpine's ISO and the builder
  VM's tools in an `offline` folder next to the app; builds from an ISO then need no network.
- **Every system builds on Windows:** Fedora Atomic (Silverblue, Kinoite, ...), Bazzite and
  NixOS now build in the Windows builder VM too.
- **Tool check on Linux:** the Review screen lists any tools the build needs that this PC lacks
  (e.g. wimlib and ntfs-3g for Windows To Go) with the install command for this distribution.
- Windows To Go on Linux: the edition picker (Home, Pro, Education, ...) lists what the ISO
  holds, as on Windows (read through udisks, no password).
- The Windows To Go tab picks Windows To Go right away (it is the only system there), and the
  edition list is wide enough for the longest names.
- Windows To Go: the finished screen says the first start restarts on its own a few times
  while Windows sets itself up.
- **Copy log** on the progress screen, with Hitch's version and the OS, for bug reports.
- The first-start screen names Ubuntu's flavours (Lubuntu, Kubuntu, ...) instead of "Ubuntu".

### Changed
- **The Linux packages are now called `hitch-os`** (`apt install hitch-os`, `dnf install
  hitch-os`, `pacman -S hitch-os`). Debian, Ubuntu and Fedora have an unrelated TLS proxy
  called `hitch` with a higher version, which `apt install hitch` picked instead. Existing
  installs move over by themselves on the next upgrade, and the other `hitch` is never touched.
- The deb and rpm bring in what Windows To Go (wimlib, ntfs-3g), virtual disks (qemu-img) and
  Fedora builds (erofs-utils) need, as recommended packages; podman (Atomic, NixOS) is suggested.
- Pre-releases reach only the Beta update channel, not the package repositories or `install.sh`.
- The builder VM's tools are fetched by the app over the PC's own connection (much faster than
  from inside the VM); old Alpine downloads are removed.
- The work folder holds builds only.
- Package metadata (deb, rpm, pacman, AUR, winget) gives the license as Apache-2.0.

### Fixed
- **Windows To Go made on Linux** starts: Hitch now writes the boot configuration (BCD) itself,
  as bcdboot does on Windows. Before, the drive got the installer's and stopped at error
  0xc000000f.
- **Windows To Go, several drives at once:** each drive's boot configuration follows the new
  partition IDs the drive gets, so every drive starts, not only the first.
- **Windows To Go:** the PC's own internal disks now start offline on a portable drive, as
  Windows To Go intends (SanPolicy 4 is written into the drive's registry; the unattend.xml
  setting it was in never took effect).
- **Linux AppImage:** installs that need root (direct-to-drive, and the fallbacks when the
  rootless way is unavailable) failed with "Permission to change drives was not given".
- **First-start account screen** on systems without `/dev/fb0` (Fedora 44 and later): it now
  draws through DRM instead of falling back to text, and it makes the account on Fedora Atomic,
  Bazzite and openSUSE Leap 16 too.
- Drag and drop on Windows (the installer no longer starts Hitch elevated).
- In the Windows builder VM, Fedora, Arch, CachyOS and openSUSE builds could fail when the new
  partitions showed up late.
- A restart or power cut while the first account was being made left an account without a
  password that blocked the username; the next start now removes it and asks again.
- The System screen's drop box no longer turns into a tall column next to a long ISO name.

## [0.1.0] - 2026-12-16

The first stable release.

### Added (since 0.1.0-rc.5)
- **Windows To Go** (supported): from a Windows ISO you supply, on Windows (DISM, bcdboot) or
  Linux (wimlib); edition picker, computer name, a preset account, and a direct-to-drive mode for
  a single drive.
- **NixOS** (GNOME, KDE Plasma, Xfce, Minimal), declarative, keeping its drive IDs, hostname and
  time zone across `nixos-rebuild`.
- **This PC only** mode: a UEFI boot entry on first start, and Windows feature upgrades allowed.
- Direct-to-drive builds on Linux.
- Self-updater progress bar, resumed downloads, and an automatic restart after a silent Windows
  update; the version badge switches the update channel.
- Packages: self-updating AppImage via `install.sh`, a signed pacman repository, AUR and winget
  manifests, zypper instructions.
- Erasing an internal drive asks you to type its name.

## [0.1.0-rc.5] - 2026-12-15

### Added
- **Fedora Atomic & Bazzite (`bootc` / OSTree) builder (`atomic`):** builds portable, updatable drives directly from official OCI `bootc` container images via `podman` / `docker` (`bootc install to-disk --via-loopback --generic-image --filesystem ext4 --wipe`):
  - **Fedora Atomic Desktops:** Silverblue, Kinoite, Sway Atomic, Budgie Atomic, and COSMIC Atomic (44 & 45; **Secure Boot on**, **SELinux enforcing**; Silverblue `de_DE` & Kinoite boot-tested).
  - **Bazzite:** KDE Plasma, GNOME, NVIDIA KDE, NVIDIA GNOME, and Deck / Handheld (**SELinux enforcing**; Bazzite KDE boot-tested).
  - First-boot services install into writable `/var/usrlocal/libexec/hitch/` so they survive future `bootc upgrade` updates; `hitch-firstboot` resolves OSTree `composefs`/`overlay` roots via `/sysroot`, and `hitch-account` seeds `nss-altfiles` system groups cleanly.
- **openSUSE Leap 16.0 (KDE Plasma & GNOME):** added official Leap 16.0 OEM `.raw.xz` support with btrfs subvolume extraction, `jeos-firstboot` removal, and SELinux enforcing labeling. Both KDE (`de_DE`) and GNOME boot-tested with **Secure Boot on**.
- **More Arch Linux & CachyOS desktops:** added **Cinnamon, MATE, LXQt, Budgie, COSMIC, Sway, Hyprland, and i3** alongside KDE Plasma, GNOME, Xfce, and Arch Minimal (Arch Hyprland boot-tested).
- **Disabled Download button & Get ISO link:** distros that Hitch cannot auto-download now visibly grey out **Download for me** and display a clickable **Get ISO ↗** link to the distro's official download page.

### Fixed
- **Strict PAM `chpasswd` fallback:** `hitch-account` now falls back to `usermod --password "$(openssl passwd -6 ...)"` when a distro's PAM policy (such as openSUSE Leap 16.0) rejects `chpasswd`.

## [0.1.0-rc.4] - 2026-12-15

### Added
- **openSUSE Tumbleweed Live builder (`open-suse`):** full support for **openSUSE Tumbleweed** across **KDE Plasma**, **GNOME**, and **Xfce** with automatic ISO download + SHA-256 verification, signed `shim.efi` + `grub.efi` (**Secure Boot on**), persistent `dracut` `hostonly="no"` for portable `zypper dup` kernel updates, and live-session cleanup. Boot-tested on native Linux (`de_DE`), rootless Linux, Windows builder VM, and twin-drive.
- **Arch Linux & CachyOS builder (`arch`):** installs fresh rolling systems directly from Arch's official `archlinux-bootstrap-x86_64.tar.zst` via `pacstrap` — no live ISO required:
  - **Arch Linux:** KDE Plasma, GNOME, Xfce, and Minimal (boot-tested on native Linux `de_DE` and Windows builder VM).
  - **CachyOS:** KDE Plasma, GNOME, and Xfce with the official CachyOS repository, signing key, `linux-cachyos` kernel, and desktop settings preconfigured (boot-tested on native Linux and twin-drive).
  - Strips `autodetect` from `/etc/mkinitcpio.conf` for cross-PC portability, installs `systemd-boot` on the removable UEFI path (`EFI/BOOT/BOOTX64.EFI`), and adds a pacman hook (`/etc/pacman.d/hooks/95-hitch-kernel-sync.hook`) so future `pacman -Syu` kernel updates sync automatically to the ESP.
- **Pop!_OS promoted to supported:** both **Pop!_OS 24.04** and **26.04** (Intel/AMD & NVIDIA) are now promoted from Experimental to Supported after passing automated boot tests (including twin-drive) and real-hardware verification.

### Changed
- **Header & title-bar polish:** tightened top bar spacing, top-aligned window control glyphs with the `hitch` wordmark, and middle-aligned the step strip (`1 System`, `2 Drives`, …) alongside the branding.

## [0.1.0-rc.3] - 2026-12-15

### Added
- **Graphical first-boot account setup (`hitch-setup`):** fullscreen Paper (Light) framebuffer GUI shown before the login screen on systems that don't create the first user themselves (KDE, Xfce, Cinnamon, MATE, COSMIC, Pop!_OS, Fedora Spins/Labs, Debian, Mint, Zorin, Kali, etc.). Supports **Your name**, live **Username** suggestion, **Computer name** (pre-filled from the drive's hostname), **Password** (with Show/Hide toggle), **Confirm password**, and both keyboard and mouse input. Automatically falls back to plain text on serial consoles and headless servers.
- **Pop!_OS native `systemd-boot` + `kernelstub` + 4 GiB Recovery partition:** Pop!_OS 24.04 & 26.04 now install with a 1 GiB ESP (`systemd-boot` on `EFI/BOOT/BOOTX64.EFI`), a 4 GiB FAT32 Recovery partition (`/recovery`), and `kernelstub` configuration so `apt` kernel updates and `Pop_OS-oldkern` rollback work natively like a standard full install. Both 24.04 (twin-drive) and 26.04 boot-tested.
- **Official APT & DNF repositories:** GPG-signed `apt` (Debian/Ubuntu/Mint/Zorin/Pop!_OS/LMDE/Kali) and `dnf` (Fedora/openSUSE) repositories published automatically on GitHub Pages for native package-manager updates.
- **Visible app version:** displays the running version (`v0.1.0-rc.3`) in the top-right header.

### Fixed
- **Self-updater version detection:** stamped `HITCH_VERSION` from the release tag in CI so release-candidate builds default to the Beta channel and properly detect newer RCs.
- **Fedora future kernel updates:** persisted `hostonly="no"` in `/etc/dracut.conf.d/99-hitch-portable.conf` and added `/etc/kernel/install.d/99-hitch-grub.install` so `dnf upgrade` keeps initramfs images portable and regenerates `/boot/grub2/grub.cfg` automatically.
- **`hitch-helper` multi-drive personalization:** extended ESP UUID rewriting to also update `loader/entries/*.conf` and rename `EFI/Pop_OS-<uuid>` per drive.

## [0.1.0-rc.2] - 2026-12-15

### Added
- **Fedora Live builder (`fedora-live`):** full support for **Fedora 45 and 44** across all 22 official editions — Workstation, KDE Plasma, all 12 Spins (Xfce, Cinnamon, MATE-Compiz, LXQt, LXDE, Budgie, COSMIC, Sway, i3, MiracleWM, Sugar on a Stick, KDE Plasma Mobile), and all 8 Labs (Security Lab, Design Suite, Games, Jam, Scientific, Astronomy, Python Classroom, Robotics on 44).
  - Automatic ISO downloads and SHA-256 verification via Fedora's `releases.json` API.
  - Boots with **Secure Boot on** and **SELinux enforcing** (native Linux `pkexec`, Windows builder VM, and twin-drive installs all boot-tested).
- **Debian Live builder (`debian-live`):** full support for:
  - **Debian 13 (Trixie) Live** across all 7 desktops (GNOME, KDE Plasma, Xfce, Cinnamon, MATE, LXQt, LXDE) with automatic downloads and OpenPGP signature verification (`SHA256SUMS.sign`). Tested native, rootless, Windows builder VM, and twin-drive.
  - **LMDE 7 (Cinnamon)** as an edition under the Linux Mint card, with automatic downloads and OpenPGP signature verification.
  - **Kali Linux 2026.3 Live** (bring your own ISO; boots with Secure Boot off).
- **Ubuntu Server:** added under the Ubuntu card (`26.04 LTS` boot-tested with Secure Boot on and first-boot account creation).
- **Custom Hitch dropdown picker:** replaced Iced's default `pick_list` with a light-themed, height-capped (`320px`) dropdown featuring a thin pill-rounded scrollbar inset inside the menu border and smooth scrolling — built for long edition lists like Fedora's 22 editions.
- **4-column system grid:** organized Linux system cards into balanced family columns (Ubuntu, Fedora, Debian, Arch + derivatives underneath).
- **Planned cards:** added upcoming cards for Arch Linux and openSUSE Tumbleweed.

### Fixed
- **Fedora SELinux & GRUB:** labeled `/usr/lib/hitch/*` as `bin_t` (with persistent `file_contexts.local`) so `hitch-firstboot` and `hitch-account` run cleanly under SELinux enforcing, and added `fs-uuid` / `PARTLABEL` fallback in GRUB when signed Fedora GRUB omits the `probe` module.
- **Fedora EROFS sizing & VM builds:** used `du --apparent-size` so EROFS compressed blocks don't undersize the root partition, and sized loop devices before partitioning inside the Windows builder VM.
- **Fedora Linux rootless fallback:** cleanly returns exit code `42` when invoked unprivileged so the Linux app falls back to `pkexec` (kernel EROFS mount + build-time SELinux labeling) instead of stalling in user-space `fsck.erofs`.
- **Kali unsigned GRUB fallback:** handled `has no installation candidate` / `Unable to locate package` when installing GRUB on Kali Live ISOs without signed packages in the ISO pool.

## [0.1.0-rc.1] - 2026-12-14

### Added
- Initial pre-release of Hitch for **Windows (x64)** (`Setup.exe` installer and portable `.zip` with bundled QEMU + static Linux builder VM) and **Linux (x86_64)** (`AppImage`, `.deb`, `.rpm`, `.tar.gz`, and AUR `PKGBUILD`).
- Boot-tested support for **Ubuntu** (26.10, 26.04, 24.04, 22.04), all **10 Ubuntu flavours**, **Linux Mint** (22.3, 21.3 — Cinnamon, MATE, Xfce), **Zorin OS** (18, 17), and **Pop!_OS** (26.04, 24.04).
- Multi-drive parallel writes with per-drive GPT GUIDs, `machine-id`, SSH host keys, and hostnames (`lab-1`, `lab-2`, …).
- Rootless Linux builds (user namespace) and `udisks2` + `polkit` drive writes with `pkexec` fallback; UAC-elevated disk helper on Windows.
- In-app SHA-256 verified self-updater (Stable / Beta channels) for Windows installs and Linux AppImages.
