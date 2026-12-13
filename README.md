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

> Status: early prototype. Working so far: `hitch-core` (catalog, drives,
> install plans, safety checks, first-boot config), `hitch-helper` (Linux drive
> listing, raw write and verify), the first-boot service, and a first Ubuntu
> builder that has not yet been tested on a real ISO. No GUI yet.

## Planned systems

Ubuntu and its flavours, Fedora and its spins, Linux Mint, Zorin OS, Pop!_OS,
CachyOS, NixOS, Bazzite, and Windows To Go (with your own ISO).

Everything is built on your own PC from each project's official sources or from
an ISO you supply. Hitch does not host or redistribute operating system images.

## Layout

```
hitch/
├─ crates/
│  ├─ hitch-core     # catalog, drives, install plans, safety checks, first-boot config
│  ├─ hitch-helper   # privileged: list, write and verify drives (Linux for now)
│  ├─ hitch-builder  # builds a portable os.img (Ubuntu-style ISOs, Linux for now)
│  └─ hitch-gui      # the app (hitch-os): choose a system, drives, options; watch it work
│  (planned: hitch-cli)
├─ assets/brand/     # logo, icons and colours (see its README)
├─ assets/firstboot/ # first-boot service installed into every built system
├─ assets/linux/     # desktop entry
├─ builder-vm/       # planned: the small builder Linux used on Windows
└─ catalog/          # distro catalog (signed in releases)
```

## Build

```
cargo test
```

On Linux, `cargo test` also runs the first-boot script's own tests (needs bash).

Try the helper on Linux (writing needs root for now; udisks2/polkit support is planned):

```
cargo run -p hitch-helper -- list
sudo ./target/debug/hitch-helper write --image os.img --target /dev/sdX --verify
```

It refuses the disk the running system is on, drives under 16 GB, and drives
smaller than the image.

Build an image from an Ubuntu ISO (Linux, root for now; nothing is written to any drive):

```
cargo build -p hitch-builder
sudo ./target/debug/hitch-build ubuntu --iso ubuntu-24.04-desktop-amd64.iso --out os.img
```

Try the app. `--demo` shows made-up drives and a simulated install, so it is safe on any PC:

```
cargo run -p hitch-gui -- --demo
```

Without `--demo` it lists real drives through `hitch-helper` and, on Linux, builds and writes
through `hitch-build` and `hitch-helper` (asking for permission with pkexec).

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
