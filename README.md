<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark/hitch-wordmark-light.svg">
    <img src="assets/brand/wordmark/hitch-wordmark-ink.svg" alt="hitch" width="220">
  </picture>
</h1>

<p align="center">
  Install a full, persistent Linux system (or Windows To Go) onto USB drives or secondary internal drives — one drive or many at once — from Windows or Linux.
</p>

<p align="center">
  <a href="https://hitch-os.github.io">Website</a> ·
  <a href="https://github.com/hitch-os/hitch/releases">Releases</a> ·
  <a href="https://github.com/hitch-os/hitch/releases/tag/v0.1.0-rc.5">v0.1.0-rc.5</a>
</p>

Unlike live-USB tools, Hitch makes a real install: updates, apps and files stay,
and a portable drive boots on any UEFI PC.

> **Status:** [`v0.1.0-rc.7`](https://github.com/hitch-os/hitch/releases/tag/v0.1.0-rc.7) is live
> as a pre-release for Windows and Linux. Every supported system below passes automated UEFI
> boot tests (with Secure Boot where the system supports it) on both native Linux and the Windows
> builder VM.

## Download

Prebuilt packages are published on [GitHub Releases](https://github.com/hitch-os/hitch/releases)
(latest: [`v0.1.0-rc.7`](https://github.com/hitch-os/hitch/releases/tag/v0.1.0-rc.7)) and linked
from [hitch-os.github.io](https://hitch-os.github.io):

- **Windows (x64):** `Setup.exe` installer or portable `.zip` — both bundle QEMU and the Linux
  builder VM (uses WHPX hardware acceleration when available, with software fallback; no WSL2
  needed). Ready-to-submit `winget` manifests live in [`packaging/winget/`](packaging/winget/).
- **Linux (x86_64):** `AppImage`, `.deb`, `.rpm`, or `.tar.gz`, or install via the official APT / DNF / Zypper repositories (or AUR `PKGBUILD` in [`packaging/aur/`](packaging/aur/)) for automatic updates:

  **Debian / Ubuntu / Mint / Zorin / Pop!\_OS / LMDE / Kali (`apt`):**
  ```bash
  curl -fsSL https://hitch-os.github.io/hitch/apt/hitch.gpg | sudo tee /usr/share/keyrings/hitch-archive-keyring.gpg >/dev/null
  echo "deb [arch=amd64 signed-by=/usr/share/keyrings/hitch-archive-keyring.gpg] https://hitch-os.github.io/hitch/apt stable main" | sudo tee /etc/apt/sources.list.d/hitch.list >/dev/null
  sudo apt update && sudo apt install hitch
  ```

  **Fedora (`dnf`):**
  ```bash
  sudo curl -fsSL https://hitch-os.github.io/hitch/rpm/hitch.repo -o /etc/yum.repos.d/hitch.repo
  sudo dnf install hitch
  ```

  **openSUSE (`zypper`):**
  ```bash
  sudo zypper addrepo --refresh https://hitch-os.github.io/hitch/rpm/hitch.repo
  sudo zypper --gpg-auto-import-keys refresh
  sudo zypper install hitch
  ```

  **Arch Linux / CachyOS (`pacman` repository):**
  ```bash
  curl -fsSL https://hitch-os.github.io/hitch/arch/hitch.asc | sudo pacman-key --add -
  sudo pacman-key --lsign-key "$(curl -fsSL https://hitch-os.github.io/hitch/arch/hitch.asc | gpg --show-keys --with-colons | awk -F: '/^fpr:/ {print $10; exit}')"
  printf '\n[hitch]\nServer = https://hitch-os.github.io/hitch/arch/$arch\n' | sudo tee -a /etc/pacman.conf >/dev/null
  sudo pacman -Sy hitch
  ```
  *(AUR `PKGBUILD` also available in [`packaging/aur/`](packaging/aur/).)*

  **Any Linux distro (self-updating AppImage, no root needed):**
  ```bash
  curl -fsSL https://hitch-os.github.io/hitch/install.sh | sh
  ```

Every release includes `SHA256SUMS`.

**Updates:** Windows installs (installer and portable) and Linux AppImages support in-app
self-update against GitHub Releases on the **Stable** or **Beta** channel (SHA-256 verified, and
can be turned off in settings). `.deb` and `.rpm` packages update through your system package
manager and never self-update.

## What it does

- **A real install, portable:** the drive boots on any UEFI PC via the removable boot path (no
  firmware boot entries needed, and your internal disk's EFI partition is never touched); updates,
  apps and files stay.
- **Many drives at once:** one build, written in parallel to every selected drive, each with its
  own identity (new GPT disk and partition GUIDs, machine-id, SSH host keys, and hostname such as
  `lab-1`, `lab-2`).
- **Accounts:** set one account for all drives, one per drive, or let each drive's user create
  their own on first start. Where a system's own first start cannot do that, Hitch asks on a short
  screen before the login screen. Passwords only ever leave the app as hashes.
- **Language, keyboard and time zone:** chosen in the app and built in, with language packs fetched
  during the build so the first start does not have to download them.
- **Releases from the distros themselves:** the app reads which releases are still supported
  (Ubuntu 26.04, 24.04, ...) and offers those, verifying checksums and OpenPGP signatures against
  each project's signing keys; there is no hardcoded release list to go out of date.
- **Safe and least-privileged by design:** on Linux, builds run rootless in a user namespace and
  disk writes go through `udisks2` + `polkit` (falling back to `pkexec` when needed); on Windows, a
  separate elevated helper handles disks via UAC. The helper re-checks every target itself and
  never touches the disk the running system is on.

## Systems

| System | Editions | Boot-tested (2026-12-15) |
|---|---|---|
| Ubuntu | Desktop, Server | 26.10, 26.04 (Desktop & Server), 24.04, 22.04 |
| Ubuntu flavours | Kubuntu, Xubuntu, Lubuntu, Ubuntu MATE, Budgie, Studio, Unity, Cinnamon, Edubuntu, Kylin | 26.10, 26.04 (not MATE), 24.04 |
| Linux Mint | Cinnamon, MATE, Xfce, LMDE | 22.3, 21.3, LMDE 7 |
| Zorin OS | Core | 18, 17 |
| Pop!_OS | Intel/AMD, NVIDIA | 26.04, 24.04 (native `systemd-boot` + Recovery; Secure Boot off) |
| Debian | Live (GNOME, KDE Plasma, Xfce, Cinnamon, MATE, LXQt, LXDE) | 13 (Trixie) |
| Kali Linux | Live (from your own ISO) | 2026.3 (Secure Boot must be off) |
| Fedora | Workstation, KDE Plasma, all 12 Spins, all 8 Labs, Atomic (Silverblue, Kinoite, Sway, Budgie, COSMIC) | 45 & 44 (all 22 Live + Atomic `bootc`; Secure Boot & SELinux enforcing) |
| Bazzite | KDE Plasma, GNOME, NVIDIA KDE, NVIDIA GNOME, Deck / Handheld | Stable (`bootc` OCI; SELinux enforcing, Secure Boot off or key enrollment) |
| openSUSE | Tumbleweed (KDE, GNOME, Xfce), Leap 16.0 (KDE, GNOME) | Tumbleweed (native, rootless, VM, twin-drive) & Leap 16.0 (Secure Boot & SELinux enforcing) |
| Arch Linux | KDE Plasma, GNOME, Xfce, Cinnamon, MATE, LXQt, Budgie, COSMIC, Sway, Hyprland, i3, Minimal | Rolling (native, VM, Hyprland; Secure Boot must be off) |
| CachyOS | KDE Plasma, GNOME, Xfce, Cinnamon, MATE, LXQt, Budgie, COSMIC, Sway, Hyprland, i3 | Rolling (native, twin-drive; Secure Boot must be off) |
| NixOS | GNOME, KDE Plasma, Xfce, Minimal | 26.11 & 26.05 (declarative `nixos-install`; Secure Boot must be off) |
| Windows To Go | Windows 11 / 10 (from your own ISO) | Real-hardware tested (UEFI + Secure Boot, OOBE or preset account, direct-to-drive on Windows & Linux) |

Each boot test builds from the official ISO, writes it as a USB stick, boots it in a fresh UEFI PC
(Secure Boot on where the system supports it), and checks the first start in a language other than
English and that an account can be created there.

Releases not boot-tested yet are offered but marked "Untested" in the app.

Everything is built on your own PC from each project's official ISO, downloaded by Hitch from the
project's servers (checksums verified, and signatures where the project signs them) or supplied by
you. Hitch does not host or redistribute operating system images. If you distribute drives made
with Hitch to the public, check the distribution's trademark policy.

## Planned features

- **ARM64 (`aarch64`) support:** native ARM64 builds of the Hitch app (Windows on ARM, Linux ARM64) and building portable ARM64 distro drives.
- **Virtual disk support:** install directly to virtual disk images (`.vhd` / `.vhdx`, `.qcow2`, `.vmdk`, raw `.img`) or clone an existing virtual disk onto physical USB/secondary drives.
- **Dual / multi-boot installation support:** install alongside an existing OS or place multiple full systems on one drive with a shared boot menu.
- **Legacy BIOS installation support:** MBR + BIOS boot path alongside UEFI for older hardware.
- **Standalone Hitch Live ISO:** bootable Hitch environment with Wi-Fi setup, lightweight browser, and torrent downloader so you can run Hitch on any PC without Windows or an installed Linux OS (and flash the Hitch Live ISO directly from the Hitch app).

## Testing

Every push runs `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test` on Linux and
Windows (`.github/workflows/ci.yml`). The boot test (`.github/workflows/boot-test.yml`, started
by hand) builds a system from an official ISO with `ci/boot-test.sh`, writes it as a USB stick
would be written, then boots it in QEMU with UEFI and Secure Boot and checks the first start.
Release builds (`.github/workflows/release.yml`) package and smoke-test all Windows and Linux
artifacts and publish `SHA256SUMS`.

## Layout

```
hitch/
├─ crates/
│  ├─ hitch-core     # catalog, drives, install plans, safety checks, first-boot config
│  ├─ hitch-helper   # privileged: list, write and verify drives (Linux and Windows)
│  ├─ hitch-builder  # builds a portable os.img from an ISO (rootless on Linux, VM on Windows)
│  ├─ hitch-setup    # fullscreen first-boot account setup (framebuffer/TTY)
│  └─ hitch-gui      # the app (hitch-os): choose a system, drives, options; watch it work
├─ assets/brand/     # logo, icons and colours (see its README)
├─ assets/firstboot/ # first-boot services installed into every built system
├─ assets/keys/      # distro signing keys for checksum lists
├─ assets/linux/     # desktop entry
├─ assets/vm/        # the builder VM's guest script (Windows hosts)
├─ catalog/          # distro catalog (signed in releases)
└─ ci/               # boot test and its helpers
```

## Build from source

Requires a recent stable Rust toolchain (edition 2024).

```
cargo test
```

On Linux, `cargo test` also runs the first-boot script's own tests (needs bash).

Try the helper on Linux (uses `udisks2` + `polkit` when available, or `sudo`):

```
cargo run -p hitch-helper -- list
./target/debug/hitch-helper write --image os.img --target /dev/sdX --verify
```

It refuses the disk the running system is on, drives under 16 GB, and drives
smaller than the image.

Build an image from an ISO on Linux (runs rootless in a user namespace when available, or with
`sudo`; nothing is written to any drive):

```
cargo build -p hitch-builder
./target/debug/hitch-build ubuntu --iso ubuntu-26.04.1-desktop-amd64.iso --out os.img
```

On Windows the same build runs in QEMU (`hitch-build vm ...`); the Windows release packages bundle
QEMU.

Try the app. `--demo` shows made-up drives and a simulated install, so it is safe on any PC:

```
cargo run -p hitch-gui -- --demo
```

Without `--demo` it lists real drives through `hitch-helper`, builds through `hitch-build`
(rootless on Linux when available, falling back to `pkexec`; bundled QEMU VM on Windows), and
writes through `hitch-helper` (`udisks2` + `polkit` or `pkexec` on Linux, UAC on Windows).

## Brand

The lowercase `hitch` wordmark with its teal dot, the app icon and the colours are in
[`assets/brand`](assets/brand/README.md), with the rules for using them.

## Trademarks

Distribution and product names are trademarks of their respective owners.
Hitch is not affiliated with or endorsed by any of them.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Hitch is developed with AI assistance (Claude). All code is reviewed by the maintainers.
