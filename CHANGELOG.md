# Changelog

All notable changes to Hitch are documented in this file.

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
