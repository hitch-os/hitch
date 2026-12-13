# Hitch design doc

Dec 13, 2026 · @Rakin

## Overview

Hitch is a free, open source desktop app for Windows and Linux that installs a full, persistent Linux system (or Windows To Go) onto USB drives or secondary internal drives, one at a time or in batches. Unlike live USB tools, the result is a real install that keeps updates, apps and files.

**Goals**

- As simple as hop for one drive, as capable as Rufus for many.
- Real installs, not live systems with an overlay that fills up.
- Portable by default: a drive boots on any UEFI PC, not just the one that made it.
- Batch mode: build once, write to many drives in parallel, each with its own identity and account.
- Everything installed comes from each distro's official servers, or from an ISO the user supplies.
- No paid services: free to build, host, sign and distribute.

**Non-goals**

- macOS hosts (dropped to keep the scope to Windows and Linux).
- Hosting or redistributing distro images or Windows ISOs.
- Managing drives after first boot: each OS updates itself.
- SteamOS (dropped in favour of Bazzite).

## Architecture

Hitch is one Rust workspace: an unprivileged iced GUI, a small privileged helper that touches disks, a builder that produces the OS image, and a shared core that every part depends on.

&#91;embedded content: Hitch architecture · 5 parts on a shared core\]

The GUI plans and starts builds; only the elevated helper locks, writes and verifies drives, and every part shares `hitch-core`.

| Crate | Role | Runs as |
| --- | --- | --- |
| `hitch-core` | Catalog, ISO adapters, install plans and validation, cache, GPT GUID rewriting, batch scheduler, helper protocol | Library |
| `hitch-gui` | iced wizard (Elm pattern: state, messages, update, view); progress via Subscriptions | Normal user |
| `hitch-helper` | List, lock, unmount, write and verify drives; reports progress over stdin/stdout JSON | Elevated (UAC on Windows, udisks2 + polkit on Linux) |
| `hitch-builder` | `Builder` trait with QEMU and native-Linux backends | Normal user (QEMU) or user namespaces (native) |
| `hitch-cli` | Scriptable batch jobs for labs (later) | Either |
| `builder-vm/` | Scripts and config for the tiny builder Linux (kernel + initramfs with mmdebstrap, dnf, pacstrap, sgdisk, mkfs) | Inside QEMU |

Keeping the GUI unprivileged and isolating disk access in the helper is the same split Etcher uses. All logic lives in `hitch-core`, so the GUI stays a thin layer and a CLI is cheap to add.

GUI framework: **iced** (MIT), pure Rust, no webview. It is pre-1.0, so pin the version and upgrade on purpose. Screen reader support in iced is still limited; keyboard navigation and contrast are in our control.

## Supported systems

Five adapters cover every system on the list; build them in the order below, since the first covers half the list.

| Order | Adapter | Systems | Source | Secure Boot |
| --- | --- | --- | --- | --- |
| 1 | Casper (live ISO) | Ubuntu and all flavours, Linux Mint, Zorin OS, Pop!\_OS | ISO, layered squashfs | Works (Pop!\_OS: off) |
| 2 | LiveOS | Fedora spins | ISO, squashfs or EROFS | Works |
| 3 | Package build / Debian Live | CachyOS (pacstrap), LMDE | Official repos / ISO | CachyOS: off · LMDE: works |
| 4 | Declarative | NixOS | `configuration.nix` + `nixos-install` | Off |
| 5 | Atomic (bootc/ostree) | Fedora Atomic desktops, Bazzite | bootc image deploy | Bazzite: key enrollment on each PC, or off |
| — | Windows | Windows To Go | User-supplied ISO | See Windows To Go |

- **Casper:** newer Ubuntu ISOs use layered system images (minimal base plus layers, including language packs); the adapter stacks them in order.
- **Bazzite:** separate AMD/Intel and NVIDIA images; a portable drive may later run on a different GPU, so the app suggests one but lets the user choose.
- **Not supported:** SteamOS (AMD-only, A/B image with proprietary parts). Kubuntu is supported: its oversized ISO file only breaks copy-based tools, not Hitch's unpack approach.
- Each catalog entry shows a Secure Boot badge so users know before writing.

## Building the system

The user's own PC builds every system from official sources, inside a small builder Linux; Hitch never publishes distro images.

**Where the build runs**

- **Windows:** bundled QEMU running the builder VM, accelerated by WHPX (needs the "Windows Hypervisor Platform" feature: admin + one reboot). Without it QEMU falls back to software emulation, several times slower. WSL2 is not used.
- **Linux:** native build with `mmdebstrap --mode=unshare` (no root, no VM); the same QEMU builder with KVM is the fallback.
- The VM gets three disks: the output (`os.img` or the target drive), a FAT job disk with the recipe, and a package cache disk. Networking is QEMU user mode. Progress returns over virtio-serial; the VM powers off when done.
- CI, Linux and Windows all run the same build scripts.

**Two sources**

- **ISO:** detect the distro (`.disk/info` or `os-release` inside the image), unpack the live system image onto ext4, strip live-only parts (casper/live-boot hooks, installer, live user). Works offline.
- **Packages:** `mmdebstrap`, `dnf --installroot`, `pacstrap`, or `nixos-install`, straight from official repos. Used for CachyOS, NixOS, netinst-style ISOs and custom package lists.

**Two build modes**

- **Image mode:** build `os.img` once, then write it to every drive in parallel. Default for two or more drives.
- **Direct mode:** attach the target drive itself to the builder, so no `os.img` is needed. Default for a single drive; uses far less space on the PC.

**"To go" setup, written into each distro's own config so updates keep it**

- Bootloader on the removable fallback path (`grub-install --removable`, signed shim), plus the debconf option that keeps Ubuntu's GRUB updating that path.
- Generic initramfs: `MODULES=most` (initramfs-tools), `hostonly="no"` (dracut), no `autodetect` hook (mkinitcpio).
- fstab and GRUB by PARTUUID, so the writer can give each drive unique GPT GUIDs.
- Open graphics drivers by default; proprietary NVIDIA ties a drive to one machine.
- "This PC only" mode also adds a firmware boot entry; it never touches another disk's EFI partition.

## Writing drives and safety

The helper writes raw images like Rufus and Etcher, and it can never pick the disk the running OS is on.

|  | Windows | Linux |
| --- | --- | --- |
| List drives | SetupAPI and IOCTLs (`windows` crate) | udisks2 over D-Bus (`zbus`) or `lsblk --json` |
| Prepare | Lock and dismount every volume; keep them locked so Windows doesn't remount | Unmount through udisks2 |
| Write | `\\.\PhysicalDriveN` | `/dev/sdX` opened via udisks2 |
| Elevation | Helper manifest `requireAdministrator` (UAC) | polkit prompt; nothing runs fully as root |

**Every write**

- Stream-decompress (zstd) while writing; drives in a batch write in parallel (tokio).
- Rewrite GPT disk and partition GUIDs per drive, so clones never collide when plugged in together.
- Verify after writing (blake3 or sha2).

**Safety rules**

1. The system disk is shown greyed out ("Running Windows") and can never be selected, in the GUI or the helper.
2. Internal drives sit in a section folded by default, with warnings ("Contains data", existing partitions, "contains Windows").
3. USB drives need one confirmation; internal drives need the disk's name typed.
4. Drives smaller than the system's minimum are disabled.
5. Plans are validated again in the helper against the live drive list, so an unplugged or swapped drive is refused.
6. On internal disks each OS keeps its own bootloader on its own disk; the Windows disk's EFI partition is never touched.

Prior art for the multi-drive writer: System76's Popsicle (Rust) writes one image to several USB drives at once.

## First boot and accounts

One image is copied to many drives, so anything unique to a drive or chosen by its user happens on that drive's first boot.

**The first-boot script**

1. Gives the drive its own identity: new `/etc/machine-id`, SSH host keys and hostname. Shared machine-ids cause duplicate IP addresses on one network; shared SSH keys let one drive impersonate the others.
2. Grows the root partition and filesystem to fill the drive.
3. Sets up the account, or hands over to the distro's own first-run wizard (Ubuntu OEM mode, GNOME Initial Setup, Fedora initial-setup).
4. Removes itself.

Classic distros run it as a one-shot systemd service. NixOS handles most of it declaratively. Fedora Atomic and Bazzite do it in the writable `/etc` and `/var`.

**Account options in the app**

| Mode | What happens |
| --- | --- |
| Ask on first boot (default) | The distro's wizard asks for name, password, language, keyboard |
| Same for all drives | One username and password for the batch |
| Different per drive | CSV import or table; optional generated passwords, exported as a printable list |

Extras: admin (sudo) or not, force a password change at first login (`chage -d 0`), autologin, hostname pattern such as `lab-{n}`.

**How it works**

- After writing, the helper puts `hitch/firstboot.conf` on the drive's EFI partition (FAT32, writable from Windows and Linux). It is plain `key=value` lines, so the boot script needs no JSON parser and never evaluates its contents.
- Passwords are stored only as SHA-512 crypt or yescrypt hashes, never in plain text.
- First boot creates the user (`useradd`, `chpasswd -e`), skips the wizard, then deletes the file.
- NixOS keeps `users.mutableUsers = true` so the user can be added normally.
- The cached `os.img` is never changed, so batches stay fast.

Until first boot the hash is readable by anyone holding the drive. The app recommends strong or generated passwords plus a forced change at first login.

## Windows To Go

Windows To Go uses the same pipeline as Linux: build an image once, copy it to many drives, and let Windows' own setup (OOBE) be the first-boot step. It ships on Windows hosts first.

**Getting the ISO**

- A "Get Windows ISO" button opens Microsoft's official download page in the browser; the user then picks the file. Nothing to maintain and nothing breaks when Microsoft changes its site.
- Automatic downloading (Rufus's Fido approach) is not planned: Microsoft has blocked it repeatedly, most recently in February 2026.

**Build**

1. Read `install.wim` or `install.esd`, list editions, user picks one.
2. Apply it with DISM onto NTFS inside a fixed-size VHD (raw data plus a footer, so the writer can copy it directly). `diskpart` creates VHDs on every edition.
3. `bcdboot /f UEFI` writes the boot files.
4. Set the SAN policy so the internal disks stay offline, and turn off hibernation and fast startup.
5. A never-booted applied image is already generalized: Windows creates its SID and machine name during OOBE, so cloning is safe.
6. Optional `unattend.xml` presets the account and skips OOBE screens. Its passwords are only base64-obscured, so strong passwords and a change at first login matter even more.

Linux hosts can follow later with `wimlib` inside the builder VM; creating the BCD store without Windows tools is the hard part.

**Caveats shown to users**

- Microsoft dropped official Windows To Go; big feature updates may fail on USB installs.
- Activation is usually tied to one PC; licensing terms are the user's responsibility.
- Optional skip of Windows 11's TPM, Secure Boot and RAM checks, marked unsupported by Microsoft.
- Windows is slow on cheap sticks; recommend a USB SSD.

## Disk space

A typical Linux build needs about 20 GB free on the PC, Windows To Go about 40 GB; Hitch itself is a few hundred MB. All figures are estimates.

| Item | Linux system | Windows To Go | When |
| --- | --- | --- | --- |
| App (GUI + helper) | 20–40 MB | 20–40 MB | Always |
| QEMU + builder VM | 110–300 MB (Windows only) | — | Always |
| Source ISO (if Hitch downloads it) | 3–6 GB | 5–7 GB | During build |
| Package cache | 1–3 GB | — | During build |
| Working image `os.img` (sparse) | 8–15 GB | 20–30 GB | During build (image mode) |
| Cached image, zstd | 4–8 GB | 10–15 GB | Optional, kept for reuse |

**Peak free space:** about 15–25 GB for Linux, 30–40 GB for Windows To Go. Direct mode drops the `os.img` and needs roughly ISO plus package cache.

**Three ways to fit**

1. **Direct mode** for a single drive (no working image).
2. **Work folder** setting, with a per-build override on the Review screen; target drives are never offered; free space shown beside each location.
3. **Space check** before building, using each catalog entry's estimated installed size, with fixes offered: choose another folder, switch to direct mode, or clear Hitch's cache. It keeps watching during the build and stops cleanly if space runs out.

## Distribution, updates and the catalog

All releases come from GitHub Actions to GitHub Releases, both free for a public repo; new distro versions ship as signed catalog updates, not app releases.

**Channels**

| Platform | Formats | Updates |
| --- | --- | --- |
| Windows | Signed installer (MSI or NSIS/Inno via `cargo-packager`), portable `.exe`, winget, Scoop later | Self-update (installer and portable) |
| Linux | AppImage, `.deb`, `.rpm`, AUR `PKGBUILD`; Flatpak after 1.0 | AppImage self-updates; packages update through their package manager |

Self-update checks GitHub Releases on startup (can be turned off), verifies the signature, then replaces the app (`self_update` crate or Velopack). Package installs never self-update. Channels: stable and beta.

**The catalog**

- A TOML or JSON index in the repo: each distro and version, its adapter or recipe, official ISO URLs and checksums, supported or experimental, Secure Boot badge, estimated installed size.
- Downloaded on startup and verified with a minisign (ed25519) signature against a key built into the app. A tampered catalog is never accepted.
- The builder VM is a separately signed component, downloaded on first use.

**Cached images**

- Keyed by distro, version, recipe version and date; age shown ("built 23 days ago").
- Refresh runs the package manager's upgrade on the cached image instead of rebuilding.
- Old images are cleaned up under a size limit.

**Drives already written** update themselves (apt, dnf, pacman, `nixos-rebuild`, bootc, Windows Update). The "to go" settings live in each distro's own config so updates keep them. A later Repair feature re-applies bootloader and initramfs fixes to a drive that stopped booting.

**Trust**

- Authenticode signing via SignPath Foundation on Windows (the helper too, since UAC shows its publisher).
- minisign or Sigstore signatures on every release file, GitHub artifact attestations, and SHA-256 checksums.

## UI design

Hitch is a single 1100×640 window with a four-step wizard and two follow-up screens; the clickable mockups are in [Hitch app screens](https://claude.ai/artifact/Wh1ZJ2459KL1VUhNftq8oZ).

| Screen | What it holds |
| --- | --- |
| 1 System | Linux / Windows To Go tabs, search, distro cards, source choice (download or my ISO), drop an ISO anywhere |
| 2 Drives | Live USB list with tick boxes and hints (Recommended, Slow, Too small); internal drives folded; system disk locked |
| 3 Options | Portable or This PC only; accounts (ask, same for all, per drive); Advanced: hostname pattern, build mode, work folder |
| 4 Review | Plain summary, per-drive hostnames, checks (space, Secure Boot, download size, time), erase confirmation |
| 5 Progress | Stage bar, one row per drive with speed and time left, slow-drive warning, scrolling log, Cancel |
| 6 Done | Result per drive, Eject all, keep the image, boot-menu keys by PC brand |

**Visual language**

- Wordmark: "hitch", all lowercase, Space Grotesk 600 with tight letter spacing. Body text Inter.
- Header blends into the window: no bar or border; steps as plain text, the current one dark with a thin teal underline.
- Light grey window (`#F7F7F5`), white panels, one teal accent (`#0F766E`); amber for "check this", red only for erasing.
- Distro cards: tall (144 px), name and version only, no logos or initials. Each card is a soft pastel of its distro's brand colour with dark text; the selected card turns to the vivid brand shade with white text.
- Exact brand colour values still need to come from each project's brand guide.

**Accessibility and language**

- Real buttons, labels and inputs; 4.5:1 text contrast as the target. The lighter selected-card shades (Mint, Zorin, Pop!\_OS, CachyOS) fall short with white small text and need a fix before release.
- Translations via Fluent from the start; Bangla is a good early one.

## Licensing, trademarks and logos

Hitch is Apache-2.0, ships no distro images, and names distros in plain text only. This is a summary of published policies, not legal advice.

**Hitch's license**

- Apache-2.0, single license (also avoids any SignPath dual-licensing question). `LICENSE` plus a `NOTICE` crediting QEMU and the builder VM. Copyright line: "The Hitch Authors".
- AI-assisted code is fine to license: Anthropic's terms assign output rights to the user. Never port or closely copy GPL code (Rufus, Fido) into Hitch; use it only to understand what it does.
- README line: "Hitch is developed with AI assistance (Claude). All code is reviewed by the maintainers."

**What Hitch ships, and what it owes**

| Component | License | Obligation |
| --- | --- | --- |
| iced and most crates | MIT / Apache-2.0 | Attribution |
| QEMU | GPLv2 | Separate program (aggregation); include license and publish matching source |
| Builder VM (kernel, busybox, mmdebstrap, dnf, pacman) | Mostly GPLv2+ | Same: publish source tarballs for the exact versions with each release |
| wimlib (later) | GPL/LGPL | Keep it a separate tool inside the builder VM, not linked |

**Distro trademarks**

- Because each user's PC builds its own system from official packages, Hitch never redistributes a modified distro. Ubuntu explicitly allows changes for personal or internal organisational use.
- Name the builder VM as Hitch's own ("based on Debian" is fine; Debian can't be the product name).
- Wording in the app describes, never endorses: no "official" or affiliation claims.
- Users who hand out drives to the public become distributors themselves; the batch screen and docs carry a one-line note to check the distro's trademark policy.

**Logos**

| Project | Logo use |
| --- | --- |
| Ubuntu (and flavours) | Needs Canonical's written permission |
| Fedora | Only under its guidelines; ask logo@fedoraproject.org |
| Linux Mint | No rule for third-party apps; ask |
| NixOS | Logo is CC BY 4.0, but a trademark policy is being drafted (trademark granted June 2026) |
| Pop!\_OS | Registered System76 trademark, no public policy; ask |
| Zorin OS, CachyOS, Bazzite | No published policy found; ask |
| Windows | Logos need a Microsoft license; plain text is fine |

Decision: names only, no logos or initials, until permissions arrive. No distro name or logo in Hitch's own branding.

## Name and project setup

The brand is **Hitch**; everything technical is `hitch-os`, because `hitch` clashes with Varnish Software's TLS proxy of the same name in Linux repos.

| Thing | Name | Status |
| --- | --- | --- |
| Brand in the app | hitch (lowercase wordmark) | Decided |
| GitHub org | `hitch-os` | Looked free; create it to confirm |
| Website | `hitch-os.github.io` (no paid domain) | Follows from the org |
| Repo | `github.com/hitch-os/hitch` | To create |
| Crate, command, packages | `hitch-os` | Crate looked free on crates.io |

Taken already: GitHub `hitch`, `hitchos`, `gethitch`; crates.io `hitch`. No USB or OS-install tool named Hitch was found. A trademark search (USPTO, WIPO Global Brand Database) is still to do.

**Scope decisions**

- Hosts: Windows and Linux. macOS dropped (would need emulation on Apple Silicon and a $99/year Apple Developer fee).
- No WSL2: the bundled QEMU builder replaces it.
- Distros: as in Supported systems; SteamOS dropped, Bazzite kept.
- Targets: USB drives and secondary internal drives.

**Repo layout**

```
hitch/
├─ crates/
│  ├─ hitch-core
│  ├─ hitch-helper
│  ├─ hitch-builder
│  ├─ hitch-gui
│  └─ hitch-cli      (later)
├─ builder-vm/
└─ catalog/
```

## Open questions and next steps

The next milestone is a working Linux prototype: Ubuntu from an ISO, written to one USB drive, booting on a second PC.

**Next steps**

- [ ] Create the `hitch-os` GitHub org and repo; add `LICENSE`, `NOTICE`, README with the AI-assistance line
- [ ] Finish the workspace scaffold (`hitch-core` types and safety checks are started)
- [ ] Linux helper: list drives and write through udisks2
- [ ] Casper adapter + native Linux builder for Ubuntu
- [ ] First-boot service (identity, grow partition, accounts from `hitch/firstboot.conf`)
- [ ] iced GUI for the six screens
- [ ] Windows: QEMU builder and `\\.\PhysicalDriveN` writer
- [ ] Signed catalog and CI release pipeline; apply to SignPath after the first release

**Open questions**

- Exact brand colours for the distro cards (from each brand guide), and a fix for the four selected shades that fail contrast with white text.
- Trademark search for "Hitch" in software.
- Logo permission emails: send them, or stay names-only for 1.0?
- Minimum and estimated installed size per distro for the catalog.
- Does SignPath accept the project as planned (single Apache-2.0 license, CI builds)?
