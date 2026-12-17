<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark/hitch-wordmark-light.svg">
    <img src="assets/brand/wordmark/hitch-wordmark-ink.svg" alt="hitch" width="220">
  </picture>
</h1>

<p align="center">
  <b>A real Linux install on a USB drive, or on fifty.</b><br>
  Hitch puts a full, persistent Linux system (or Windows To Go) onto USB drives and spare
  internal drives, one or many at once, from Windows or Linux.
</p>

<p align="center">
  <a href="https://hitch-os.github.io"><b>Website</b></a> ·
  <a href="https://hitch-os.github.io/#download"><b>Download</b></a> ·
  <a href="https://github.com/hitch-os/hitch/releases/latest">Latest release</a> ·
  <a href="https://github.com/hitch-os/hitch/issues">Report a problem</a>
</p>

<p align="center">
  <img src="https://hitch-os.github.io/assets/shots/1-system.png" alt="Hitch's first screen: pick a system such as Ubuntu, Fedora, Debian or Arch Linux" width="860">
</p>

## What is Hitch?

A live USB starts fresh every time you boot it. A drive made with Hitch is a **normal install**,
like the one on a laptop's own disk: your apps, settings and files stay, and it gets updates.
Plug it into any PC, pick it from the boot menu, and it's your computer.

- **Many drives at once.** Hitch builds the system once on your PC and writes it to up to eight
  drives side by side. Each drive gets its own name (`lab-1`, `lab-2`, …) and its own IDs, so a
  classroom of drives behaves like a classroom of PCs.
- **Accounts done for you.** One account on every drive, a different one on each (import a
  CSV; Hitch can make up the passwords), or let each person create their own on first start.
- **Your language from the first start.** Language, keyboard and time zone are built in, with
  the language packs included, so nothing has to download on first start.
- **Straight from the source.** Hitch downloads each system from its own project's servers and
  checks the checksum and signature, or uses an ISO you already have. It never hosts or changes
  anyone's images.
- **Or a virtual disk.** Save the same system as a `.vmdk` (VMware, VirtualBox, QEMU), `.vhdx`
  (Hyper-V), `.vdi` or `.qcow2` file, with its own IDs and account, no drive needed.
- **Copy a disk image.** Have an image already (`.img`, `.vhdx`, `.vmdk`, `.qcow2`, `.vdi`...)?
  Hitch copies it exactly onto as many drives as you like, or into another virtual disk format.
- **Safe by design.** The disk your PC runs from is never on the list, a separate helper checks
  every drive again before writing, and erasing an internal drive means typing its name.
  Every drive is read back and checked after writing.

## Download

| Your computer | Get Hitch |
|---|---|
| **Windows 10 / 11** | [`Setup.exe`](https://github.com/hitch-os/hitch/releases/latest) or the portable [`.zip`](https://github.com/hitch-os/hitch/releases/latest/download/hitch-windows-x64.zip). Nothing else to install: builds run in a small virtual machine that comes with Hitch (no WSL). |
| **Any Linux** | `curl -fsSL https://hitch-os.github.io/hitch/install.sh \| sh` installs the AppImage for your user and keeps it up to date. |
| **Ubuntu, Debian, Mint, Fedora, openSUSE, Arch** | Add Hitch's signed package repository (below), so it updates with the rest of your system. Or grab the [`.deb`, `.rpm`, AppImage or `.tar.gz`](https://github.com/hitch-os/hitch/releases/latest). |

Hitch runs on 64-bit Intel and AMD PCs (`x86_64` / `amd64`) for now, and builds drives for them.
ARM64 (Windows on ARM, ARM64 Linux) is on the way.

Every release comes with `SHA256SUMS`. Windows installs and the AppImage update themselves
(Stable or Beta channel, SHA-256 checked, can be turned off); `.deb` and `.rpm` installs update
through your package manager.

<details>
<summary><b>Package repositories</b> (apt, dnf, zypper, pacman)</summary>

**Debian, Ubuntu, Mint, Zorin, Pop!\_OS, LMDE, Kali (`apt`):**
```bash
curl -fsSL https://hitch-os.github.io/hitch/apt/hitch.gpg | sudo tee /usr/share/keyrings/hitch-archive-keyring.gpg >/dev/null
echo "deb [arch=amd64 signed-by=/usr/share/keyrings/hitch-archive-keyring.gpg] https://hitch-os.github.io/hitch/apt stable main" | sudo tee /etc/apt/sources.list.d/hitch.list >/dev/null
sudo apt update && sudo apt install hitch-os
```

**Fedora (`dnf`):**
```bash
sudo curl -fsSL https://hitch-os.github.io/hitch/rpm/hitch.repo -o /etc/yum.repos.d/hitch.repo
sudo dnf install hitch-os
```

**openSUSE (`zypper`):**
```bash
sudo zypper addrepo --refresh https://hitch-os.github.io/hitch/rpm/hitch.repo
sudo zypper --gpg-auto-import-keys refresh
sudo zypper install hitch-os
```

**Arch Linux, CachyOS (`pacman`):**
```bash
curl -fsSL https://hitch-os.github.io/hitch/arch/hitch.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key "$(curl -fsSL https://hitch-os.github.io/hitch/arch/hitch.asc | gpg --show-keys --with-colons | awk -F: '/^fpr:/ {print $10; exit}')"
printf '\n[hitch]\nServer = https://hitch-os.github.io/hitch/arch/$arch\n' | sudo tee -a /etc/pacman.conf >/dev/null
sudo pacman -Sy hitch-os
```

An AUR `PKGBUILD` and `winget` manifests are in [`packaging/`](packaging/).
</details>

## How it works

1. **Pick a system.** Hitch lists the releases each project still supports. Choose
   *Download for me*, or drop an ISO you already have on the window: Hitch recognises it.
2. **Pick the drives.** One USB stick, a box of them, a spare internal drive, or a virtual disk file.
3. **Choose a few options**, or keep the defaults: account, language, time zone, and whether the
   drive should boot on any PC (*Portable*) or join this PC's boot menu (*This PC only*).
4. **Write.** Hitch builds the system on your PC, writes every drive at once and checks each one.
   The last screen shows the boot menu key for each PC brand.

<p align="center">
  <img src="https://hitch-os.github.io/assets/shots/5-progress.png" alt="Hitch writing three drives at once" width="49%">
  <img src="https://hitch-os.github.io/assets/shots/6-done.png" alt="Three drives ready, with each PC brand's boot menu key" width="49%">
</p>

## Systems

Every system below is built from its official ISO and boot-tested automatically in a fresh UEFI
PC, in a language other than English, including creating an account on first start.

| System | Editions | Boot-tested |
|---|---|---|
| Ubuntu | Desktop, Server | 26.10, 26.04, 24.04, 22.04 |
| Ubuntu flavours | Kubuntu, Xubuntu, Lubuntu, Ubuntu MATE, Budgie, Studio, Unity, Cinnamon, Edubuntu, Kylin | 26.10, 26.04 (not MATE), 24.04 |
| Linux Mint | Cinnamon, MATE, Xfce, LMDE | 22.3, 21.3, LMDE 7 |
| Zorin OS | Core | 18, 17 |
| Pop!_OS | Intel/AMD, NVIDIA | 26.04, 24.04 |
| Debian | GNOME, KDE Plasma, Xfce, Cinnamon, MATE, LXQt, LXDE | 13 (trixie) |
| Kali Linux | Live desktop | 2026.3 |
| Fedora | Workstation, KDE Plasma, 12 Spins, 8 Labs; Atomic: Silverblue, Kinoite, Sway, Budgie, COSMIC | 45, 44 |
| Bazzite | KDE Plasma, GNOME, NVIDIA KDE, NVIDIA GNOME, Deck / handheld | Stable |
| openSUSE | Tumbleweed (KDE Plasma, GNOME, Xfce), Leap 16.0 (KDE Plasma, GNOME) | Tumbleweed, Leap 16.0 |
| Arch Linux | KDE Plasma, GNOME, Xfce, Cinnamon, MATE, LXQt, Budgie, COSMIC, Sway, Hyprland, i3, Minimal | Rolling |
| CachyOS | KDE Plasma, GNOME, Xfce, Cinnamon, MATE, LXQt, Budgie, COSMIC, Sway, Hyprland, i3 | Rolling |
| NixOS | GNOME, KDE Plasma, Xfce, Minimal | 26.11, 26.05 |
| Windows To Go | Windows 11 / 10, from your own ISO | Tested on real PCs |

**Secure Boot:** Ubuntu and its flavours, Mint, Zorin, Debian, Fedora, openSUSE and Windows To Go
boot with Secure Boot on. Pop!_OS, Kali, Arch, CachyOS and NixOS need it off; Bazzite needs its
key enrolled once. The app shows this on each system's card.

Releases that haven't been boot-tested yet are still offered in the app, marked *Untested*.
If you hand out drives made with Hitch to the public, check the distribution's trademark policy.

## Questions

<details><summary><b>Will it change anything on my PC?</b></summary>

No. A *Portable* drive boots through the standard path for removable drives, so your PC's disk,
boot menu and EFI partition are never touched. *This PC only* adds the drive to that PC's boot
menu, and only when you choose it.
</details>

<details><summary><b>How fast does the drive need to be?</b></summary>

Any drive of 16 GB or more works, but a running system reads and writes many small files. A good
USB 3 stick or a small external SSD feels like a normal PC. Hitch warns you about slow drives.
</details>

<details><summary><b>Does Hitch collect anything?</b></summary>

No. There is no telemetry. The app talks only to each distribution's servers (to download and
check systems), endoflife.date (to see which releases are supported), GitHub (for updates and
the list of systems) and, on Windows, Alpine Linux's servers (for the small builder VM and its
tools). Kali hands out its live ISO only over BitTorrent, so "Download for me" on Kali joins
the torrent: other people downloading it see your IP address, and pieces are shared with them
until your copy is complete. "Use my ISO" avoids that.
</details>

## Coming next

- **Older PCs:** Legacy BIOS (MBR) boot alongside UEFI.
- **ARM64:** Hitch on Windows on ARM and ARM64 Linux, and ARM64 drives.
- **Several systems on one drive**, with a shared boot menu.
- **Hitch Live:** a bootable Hitch, for PCs with no working system.
- **Hitch for Android:** write drives from a phone or tablet over USB-C (OTG), no root needed.

## For developers

Hitch is a Rust workspace (edition 2024, recent stable toolchain):

```
hitch/
├─ crates/
│  ├─ hitch-core     # catalog, drives, install plans, safety checks, first-boot config
│  ├─ hitch-helper   # privileged: list, write and verify drives (Linux and Windows)
│  ├─ hitch-builder  # builds a portable system image from an ISO (rootless on Linux, VM on Windows)
│  ├─ hitch-setup    # fullscreen first-boot account setup
│  └─ hitch-gui      # the app (hitch-os)
├─ assets/           # brand, first-boot services, distro signing keys, desktop entry, VM guest
├─ catalog/          # the systems Hitch offers (signed in releases)
├─ ci/               # boot test and its helpers
└─ packaging/        # install.sh, AUR, winget
```

Try the app without touching any drive: `--demo` shows made-up drives and a simulated install.

```
cargo run -p hitch-gui -- --demo
cargo test
```

<details>
<summary>Builder and helper on their own</summary>

Build an image from an ISO on Linux (rootless in a user namespace when available, or with
`sudo`; nothing is written to any drive):

```
cargo build -p hitch-builder
./target/debug/hitch-build ubuntu --iso ubuntu-26.04.1-desktop-amd64.iso --out os.img
```

On Windows the same build runs in QEMU (`hitch-build vm ...`); the Windows packages bundle QEMU.

List and write drives (`udisks2` + `polkit` on Linux when available, else `sudo`):

```
cargo run -p hitch-helper -- list
./target/debug/hitch-helper write --image os.img --target /dev/sdX --verify
```

The helper refuses the disk the running system is on, drives under 16 GB, and drives smaller
than the image.
</details>

**Testing.** Every push runs `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test` on
Linux and Windows. The boot test (`.github/workflows/boot-test.yml`) builds a system from an
official ISO with `ci/boot-test.sh`, writes it as a USB stick would be written, boots it in QEMU
with UEFI and Secure Boot, and checks the first start. Releases (`.github/workflows/release.yml`)
package and smoke-test every Windows and Linux file and publish `SHA256SUMS`.

**Brand.** The lowercase `hitch` wordmark, the icon and the colours are in
[`assets/brand`](assets/brand/README.md), with the rules for using them.

## Credits

Hitch is led by [Rakin Talukder](https://rakin-talukder.com).

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Distribution and product names are trademarks of their respective owners. Hitch is not
affiliated with or endorsed by any of them.

Hitch is developed with AI assistance (Claude). All code is reviewed by the maintainer(s).
