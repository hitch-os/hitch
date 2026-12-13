# hitch

Install a full, persistent Linux system (or Windows To Go) onto USB drives or
secondary internal drives — one drive or many at once — from Windows or Linux.

Unlike live-USB tools, Hitch makes a real install: updates, apps and files stay,
and a portable drive boots on any UEFI PC.

> Status: early prototype. Only `hitch-core` (catalog, drive and install-plan
> types, safety checks) exists so far.

## Planned systems

Ubuntu and its flavours, Fedora and its spins, Linux Mint, Zorin OS, Pop!_OS,
CachyOS, NixOS, Bazzite, and Windows To Go (with your own ISO).

Everything is built on your own PC from each project's official sources or from
an ISO you supply. Hitch does not host or redistribute operating system images.

## Layout

```
hitch/
├─ crates/
│  └─ hitch-core     # catalog, drives, install plans, safety checks
│  (planned: hitch-helper, hitch-builder, hitch-gui, hitch-cli)
├─ builder-vm/       # planned: the small builder Linux used on Windows
└─ catalog/          # distro catalog (signed in releases)
```

## Build

```
cargo test
```

Requires a recent stable Rust toolchain (edition 2024).

## Trademarks

Distribution and product names are trademarks of their respective owners.
Hitch is not affiliated with or endorsed by any of them.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Hitch is developed with AI assistance (Claude). All code is reviewed by the maintainers.
