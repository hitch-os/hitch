<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark/hitch-wordmark-light.svg">
    <img src="assets/brand/wordmark/hitch-wordmark-ink.svg" alt="hitch" width="220">
  </picture>
</h1>

Install a full, persistent Linux system (or Windows To Go) onto USB drives or
secondary internal drives — one drive or many at once — from Windows or Linux.

Unlike live-USB tools, Hitch makes a real install: updates, apps and files stay,
and a portable drive boots on any UEFI PC.

> Status: early, not released yet. The app builds a system from an official ISO and writes it
> to drives on Linux; on Windows the build runs in a small bundled VM. Every Ubuntu-based
> system below passes an automated boot test (UEFI, Secure Boot where the system supports it,
> a USB stick on a fresh PC); first runs on real PCs are under way.

## What it does

- **A real install, portable:** the drive boots on any UEFI PC (the removable boot path, no
  boot entries needed), and updates, apps and files stay.
- **Many drives at once:** one build, written to every selected drive, each with its own
  identity (new partition GUIDs, machine-id, SSH keys, hostname such as `lab-1`, `lab-2`).
- **Accounts:** set one account for all drives, one per drive, or let each drive's user create
  their own on first start. Where the system's own first start cannot do that, Hitch asks on
  a short screen before the login screen. Passwords only ever leave the app as hashes.
- **Language and keyboard:** chosen in the app and built in, with the language packs fetched
  during the build, so the first start does not have to download them.
- **Releases from the distros themselves:** the app reads which releases are still supported
  (Ubuntu 26.04, 24.04, ...) and offers those; there is no list in Hitch to go out of date.
- **Safe by design:** a separate helper re-checks every target itself and never touches the
  disk the running system is on.

## Systems

| System | Editions | Boot-tested (2026-12-14) |
|---|---|---|
| Ubuntu | Desktop, Server | 26.10, 26.04, 24.04, 22.04 (desktop) |
| Ubuntu flavours | Kubuntu, Xubuntu, Lubuntu, Ubuntu MATE, Budgie, Studio, Unity, Cinnamon, Edubuntu, Kylin | 26.10, 26.04 (not MATE), 24.04 |
| Linux Mint | Cinnamon, MATE, Xfce | 22.3, 21.3 |
| Zorin OS | Core | 18, 17 |
| Pop!_OS | Intel/AMD, NVIDIA | 26.04, 24.04 (Secure Boot must be off) |
| Debian, Kali Linux, Fedora, openSUSE Tumbleweed, Arch Linux, CachyOS, NixOS, Bazzite | | planned |
| Windows To Go | from your own ISO | planned |

Each boot test builds from the official ISO, boots it as a USB stick in a fresh UEFI PC
(Secure Boot on where the system supports it) and checks the first start, in a language other
than English, and that an account can be created there.

Releases not boot-tested yet are offered but marked "Untested" in the app.

Everything is built on your own PC from each project's official ISO, downloaded by Hitch from
the project's servers (checksums verified, and signatures where the project signs them) or
supplied by you. Hitch does not host or redistribute operating system images.

## Testing

Every push runs `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test` on Linux and
Windows (`.github/workflows/ci.yml`). The boot test (`.github/workflows/boot-test.yml`, started
by hand) builds a system from an official ISO with `ci/boot-test.sh`, writes it as a USB stick
would be written, then boots it in QEMU with UEFI and Secure Boot and checks the first start.

## Layout

```
hitch/
├─ crates/
│  ├─ hitch-core     # catalog, drives, install plans, safety checks, first-boot config
│  ├─ hitch-helper   # privileged: list, write and verify drives (Linux and Windows)
│  ├─ hitch-builder  # builds a portable os.img from an ISO (natively on Linux, in a VM on Windows)
│  └─ hitch-gui      # the app (hitch-os): choose a system, drives, options; watch it work
├─ assets/brand/     # logo, icons and colours (see its README)
├─ assets/firstboot/ # first-boot services installed into every built system
├─ assets/keys/      # distro signing keys for checksum lists
├─ assets/linux/     # desktop entry
├─ assets/vm/        # the builder VM's guest script (Windows hosts)
├─ catalog/          # distro catalog (signed in releases)
└─ ci/               # boot test and its helpers
```

## Build

```
cargo test
```

On Linux, `cargo test` also runs the first-boot script's own tests (needs bash).

Try the helper on Linux (uses udisks2 + polkit when available, or `sudo`):

```
cargo run -p hitch-helper -- list
./target/debug/hitch-helper write --image os.img --target /dev/sdX --verify
```

It refuses the disk the running system is on, drives under 16 GB, and drives
smaller than the image.

Build an image from an ISO (Linux; runs without root in a user namespace when available, or
with `sudo`; nothing is written to any drive):

```
cargo build -p hitch-builder
./target/debug/hitch-build ubuntu --iso ubuntu-26.04.1-desktop-amd64.iso --out os.img
```

On Windows the same build runs in QEMU (`hitch-build vm ...`); the Windows package bundles QEMU.

Try the app. `--demo` shows made-up drives and a simulated install, so it is safe on any PC:

```
cargo run -p hitch-gui -- --demo
```

Without `--demo` it lists real drives through `hitch-helper`, builds through `hitch-build` and
writes through `hitch-helper` (asking for permission once per job: pkexec on Linux, UAC on
Windows).

Requires a recent stable Rust toolchain (edition 2024).

## Brand

The lowercase `hitch` wordmark with its teal dot, the app icon and the colours are in
[`assets/brand`](assets/brand/README.md), with the rules for using them.

## Trademarks

Distribution and product names are trademarks of their respective owners.
Hitch is not affiliated with or endorsed by any of them.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Hitch is developed with AI assistance (Claude). All code is reviewed by the maintainers.
