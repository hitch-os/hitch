//! Build a portable, declarative NixOS UEFI disk image (`os.img`) using official NixOS binary
//! caches (`cache.nixos.org`) via `podman` (`docker.io/nixos/nix:latest`) or host `nix`.
//!
//! Layout (GPT, UEFI, `systemd-boot` on removable `EFI/BOOT/BOOTX64.EFI`):
//! - Partition 1: 512 MiB FAT32 EFI System Partition (`ef00`, `hitch-esp`, mounted at `/boot`)
//! - Partition 2: ext4 root partition (`8304`, `hitch-root`, mounted at `/`)
//!
//! The installed system ships clean, editable `/etc/nixos/{configuration.nix,hardware-configuration.nix,hitch.nix}`
//! so `sudo nixos-rebuild switch` keeps working on any UEFI PC without touching host NVRAM.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use hitch_core::protocol::BuildEvent;

use crate::host::{Cmd, Host};
use crate::togo;

const FIRSTBOOT_SH: &str = include_str!("../../../assets/firstboot/hitch-firstboot.sh");
const ACCOUNT_SH: &str = include_str!("../../../assets/firstboot/hitch-account.sh");

pub const STEPS: &[&str] = &[
    "Creating the disk image",
    "Writing declarative NixOS configuration",
    "Pulling Nix builder environment",
    "Building NixOS system closure",
    "Installing NixOS and systemd-boot",
    "Finishing the disk image",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NixDesktop {
    Gnome,
    Kde,
    Xfce,
    Minimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NixProfile {
    pub desktop: NixDesktop,
    pub channel: String,
}

impl NixProfile {
    pub fn from_source(source: Option<&str>) -> Self {
        let raw = source.unwrap_or("nixos@26.05");
        let (id, ver) = match raw.split_once('@') {
            Some((i, v)) if !v.is_empty() => (i, v),
            _ => (raw, "26.05"),
        };
        let desktop = match id {
            "nixos-kde" | "kde" => NixDesktop::Kde,
            "nixos-xfce" | "xfce" => NixDesktop::Xfce,
            "nixos-minimal" | "minimal" => NixDesktop::Minimal,
            _ => NixDesktop::Gnome,
        };
        Self {
            desktop,
            channel: ver.to_string(),
        }
    }

    pub fn title(&self) -> String {
        let de = match self.desktop {
            NixDesktop::Gnome => "GNOME",
            NixDesktop::Kde => "KDE Plasma",
            NixDesktop::Xfce => "Xfce",
            NixDesktop::Minimal => "Minimal",
        };
        format!("NixOS {} ({de})", self.channel)
    }

    pub fn image_size_bytes(&self) -> u64 {
        const GIB: u64 = 1 << 30;
        match self.desktop {
            NixDesktop::Minimal => 6 * GIB,
            NixDesktop::Xfce => 10 * GIB,
            NixDesktop::Gnome | NixDesktop::Kde => 12 * GIB,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NixBuild {
    /// Catalog entry id, e.g. `nixos@26.05`, `nixos-kde@26.05`, `nixos-xfce@26.05`, `nixos-minimal@26.05`.
    pub source: Option<String>,
    pub out: PathBuf,
    pub work: PathBuf,
    pub lang: String,
    pub keyboard: Option<String>,
    pub kernel_args: Vec<String>,
    pub out_device: bool,
}

#[derive(Debug, Clone)]
pub struct Built {
    pub image: PathBuf,
    pub size_bytes: u64,
    pub system: String,
}

pub fn build(
    req: &NixBuild,
    host: &mut dyn Host,
    emit: &mut dyn FnMut(BuildEvent),
) -> Result<Built> {
    for a in &req.kernel_args {
        if !togo::valid_kernel_arg(a) {
            bail!("invalid kernel argument: {a:?}");
        }
    }
    let profile = NixProfile::from_source(req.source.as_deref());
    let mut cx = Ctx {
        host,
        emit,
        step: 0,
        undo: Undo::default(),
    };
    let result = build_inner(req, &profile, &mut cx);
    if result.is_err() {
        let _ = cx.undo.unwind_to(0, cx.host, cx.emit, false);
        if !req.out_device && !req.out.to_string_lossy().starts_with("/dev/") {
            let _ = cx.host.remove_file(&req.out);
        }
    }
    result
}

struct Ctx<'a> {
    host: &'a mut dyn Host,
    emit: &'a mut dyn FnMut(BuildEvent),
    step: usize,
    undo: Undo,
}

impl Ctx<'_> {
    fn next_step(&mut self) {
        self.step += 1;
        let label = STEPS
            .get(self.step - 1)
            .copied()
            .unwrap_or("Working")
            .to_string();
        (self.emit)(BuildEvent::Step {
            index: self.step as u32,
            total: STEPS.len() as u32,
            label,
        });
    }

    fn log(&mut self, line: impl Into<String>) {
        (self.emit)(BuildEvent::Log { line: line.into() });
    }

    fn run(&mut self, cmd: Cmd) -> Result<String> {
        (self.emit)(BuildEvent::Log {
            line: format!("$ {}", cmd.line()),
        });
        self.host.run(&cmd)
    }

    fn mount(&mut self, args: &[&str], target: &Path) -> Result<()> {
        self.host.create_dir_all(target)?;
        self.run(Cmd::new("mount").args(args).arg(s(target)))?;
        self.undo.push(Cmd::new("umount").arg(s(target)));
        Ok(())
    }
}

#[derive(Default)]
struct Undo {
    actions: Vec<Cmd>,
}

impl Undo {
    fn push(&mut self, cmd: Cmd) {
        self.actions.push(cmd);
    }

    fn unwind_to(
        &mut self,
        mark: usize,
        host: &mut dyn Host,
        emit: &mut dyn FnMut(BuildEvent),
        strict: bool,
    ) -> Result<()> {
        let mut first_err = None;
        while self.actions.len() > mark {
            let cmd = self.actions.pop().unwrap();
            emit(BuildEvent::Log {
                line: format!("$ {}", cmd.line()),
            });
            if let Err(e) = host.run(&cmd)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        if strict && let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }
}

fn build_inner(req: &NixBuild, profile: &NixProfile, cx: &mut Ctx) -> Result<Built> {
    let size = profile.image_size_bytes();
    let mnt = req.work.join("mnt");

    // 1. Creating the disk image
    cx.next_step();
    let is_block = req.out_device || req.out.to_string_lossy().starts_with("/dev/");
    if !is_block {
        if let Some(parent) = req.out.parent() {
            cx.host.create_dir_all(parent)?;
        }
        cx.run(Cmd::new("truncate").args(["-s", &size.to_string(), &s(&req.out)]))?;
    }
    // A whole-disk output (the Windows builder VM's sparse output disk, far larger than the
    // system) is used through a loop device cut to the image's size, as the other builders do.
    let target = if req.out_device {
        let l = togo::partition_whole_disk(&mut |c| cx.run(c), &s(&req.out), size)?;
        cx.undo.push(Cmd::new("losetup").args(["-d", &l]));
        l
    } else {
        cx.run(Cmd::new("sgdisk").args(togo::esp_root_layout(&s(&req.out))))?;
        s(&req.out)
    };
    let (esp_part, root_part) = if is_block {
        let dev = target.clone();
        let _ = cx.run(Cmd::new("partprobe").arg(&dev));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        (
            crate::windows::linux_partition_path(&dev, 1),
            crate::windows::linux_partition_path(&dev, 2),
        )
    } else {
        let loop_dev = cx
            .run(Cmd::new("losetup").args(["--find", "--show", "--partscan", &s(&req.out)]))?
            .trim()
            .to_string();
        cx.undo.push(Cmd::new("losetup").args(["-d", &loop_dev]));
        let _ = cx.run(Cmd::new("udevadm").arg("settle"));
        (format!("{loop_dev}p1"), format!("{loop_dev}p2"))
    };
    cx.run(Cmd::new("mkfs.vfat").args(["-F", "32", "-n", togo::ESP_FAT_LABEL, &esp_part]))?;
    cx.run(Cmd::new("mkfs.ext4").args(["-q", "-F", "-L", togo::ROOT_LABEL, &root_part]))?;

    cx.mount(&[&root_part], &mnt)?;
    cx.mount(&[&esp_part], &mnt.join("boot"))?;

    // 2. Writing declarative NixOS configuration + Hitch first-boot scripts
    cx.next_step();
    let nixos_dir = mnt.join("etc/nixos");
    let hitch_bin = mnt.join("var/lib/hitch/bin");
    cx.host.create_dir_all(&nixos_dir)?;
    cx.host.create_dir_all(&hitch_bin)?;
    cx.host.create_dir_all(&mnt.join("var/log"))?;

    let account_sh = ACCOUNT_SH.replace(
        "/usr/lib/hitch/hitch-setup",
        "/var/lib/hitch/bin/hitch-setup",
    );
    cx.host
        .write_file(&hitch_bin.join("hitch-firstboot"), FIRSTBOOT_SH, 0o755)?;
    cx.host
        .write_file(&hitch_bin.join("hitch-account"), &account_sh, 0o755)?;
    if let Some(setup_bin) = togo::find_setup_binary() {
        let dst = hitch_bin.join("hitch-setup");
        let _ = cx.run(
            Cmd::new("install")
                .args(["-m", "755"])
                .arg(&setup_bin)
                .arg(&dst),
        );
    }

    cx.host.write_file(
        &nixos_dir.join("hardware-configuration.nix"),
        &hardware_configuration_nix(),
        0o644,
    )?;
    cx.host.write_file(
        &nixos_dir.join("hitch.nix"),
        &hitch_module_nix(&req.kernel_args),
        0o644,
    )?;
    cx.host.write_file(
        &nixos_dir.join("configuration.nix"),
        &configuration_nix(profile, &req.lang, req.keyboard.as_deref()),
        0o644,
    )?;

    // 3. Pulling Nix builder environment
    cx.next_step();
    cx.log("this system has no signed bootloader: PCs need Secure Boot off to start it");
    let runtime = if cx
        .run(Cmd::new("sh").args(["-c", "command -v podman"]))
        .is_ok()
    {
        "podman"
    } else if cx
        .run(Cmd::new("sh").args(["-c", "command -v docker"]))
        .is_ok()
    {
        "docker"
    } else {
        bail!("podman (or docker) is required to build NixOS images");
    };
    let nix_img = "docker.io/nixos/nix:latest";
    cx.run(Cmd::new(runtime).args(["pull", nix_img]))?;

    // 4. Building NixOS system closure & 5. Installing NixOS and systemd-boot
    cx.next_step();
    let channel_url = format!(
        "https://channels.nixos.org/nixos-{}/nixexprs.tar.xz",
        profile.channel
    );
    let install_script = format!(
        "set -eu\n\
         export NIX_PATH=\"nixpkgs={channel_url}\"\n\
         nix-channel --add https://channels.nixos.org/nixos-{} nixos\n\
         sys=$(nix-build '<nixpkgs/nixos>' -A system -I nixos-config=/mnt/etc/nixos/configuration.nix --no-out-link)\n\
         tools=$(nix-build '<nixpkgs>' -A nixos-install-tools --no-out-link)\n\
         export PATH=\"$tools/bin:$PATH\"\n\
         nixos-install --root /mnt --system \"$sys\" --no-root-passwd --no-channel-copy\n\
         mkdir -p /mnt/boot/EFI/BOOT\n\
         if [ -f /mnt/boot/EFI/systemd/systemd-bootx64.efi ]; then\n\
           cp -f /mnt/boot/EFI/systemd/systemd-bootx64.efi /mnt/boot/EFI/BOOT/BOOTX64.EFI\n\
         fi\n",
        profile.channel,
    );
    cx.next_step();
    cx.run(Cmd::new(runtime).args([
        "run",
        "--rm",
        "--privileged",
        "--security-opt",
        "label=disable",
        "-v",
        &format!("{}:/mnt", s(&mnt)),
        "-v",
        "/dev:/dev",
        nix_img,
        "sh",
        "-c",
        &install_script,
    ]))?;

    // 6. Finishing the disk image
    cx.next_step();
    let keep_loop = cx
        .undo
        .actions
        .iter()
        .rposition(|c| c.program == "losetup")
        .map(|i| i + 1)
        .unwrap_or(0);
    cx.undo.unwind_to(keep_loop, cx.host, cx.emit, true)?;
    cx.run(Cmd::new("tune2fs").args(["-O", "metadata_csum_seed", &root_part]))?;
    cx.run(Cmd::new("e2fsck").args(["-fn", &root_part]))?;
    cx.undo.unwind_to(0, cx.host, cx.emit, true)?;

    Ok(Built {
        image: req.out.clone(),
        size_bytes: size,
        system: profile.title(),
    })
}

pub fn hardware_configuration_nix() -> String {
    r#"{ lib, modulesPath, ... }:

{
  imports = [ (modulesPath + "/profiles/all-hardware.nix") ];

  boot.initrd.availableKernelModules = [
    "xhci_pci" "ehci_pci" "ahci" "nvme" "usbhid" "usb_storage" "sd_mod" "uas"
    "virtio_pci" "virtio_blk" "virtio_scsi" "sr_mod" "ata_piix" "sdhci_pci"
  ];

  fileSystems."/" = {
    device = "/dev/disk/by-partlabel/hitch-root";
    fsType = "ext4";
  };

  fileSystems."/boot" = {
    device = "/dev/disk/by-partlabel/hitch-esp";
    fsType = "vfat";
    options = [ "fmask=0077" "dmask=0077" "nofail" ];
  };

  networking.useDHCP = lib.mkDefault true;
  nixpkgs.hostPlatform = lib.mkDefault "x86_64-linux";
}
"#
    .to_string()
}

pub fn hitch_module_nix(kernel_args: &[String]) -> String {
    let kparams: Vec<String> = kernel_args
        .iter()
        .map(|a| format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    let kparams_str = kparams.join(" ");
    format!(
        r#"{{ pkgs, ... }}:

{{
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = false;
  boot.kernelParams = [ {kparams_str} ];

  users.mutableUsers = true;
  security.sudo.wheelNeedsPassword = true;

  systemd.services.hitch-firstboot = {{
    description = "Hitch first boot: new identity, grow root, create account";
    wantedBy = [ "sysinit.target" ];
    after = [ "local-fs.target" "systemd-udevd.service" ];
    before = [ "sysinit.target" "display-manager.service" ];
    unitConfig.DefaultDependencies = false;
    unitConfig.ConditionPathExists = "!/var/lib/hitch/firstboot-done";
    path = with pkgs; [
      bash util-linux e2fsprogs parted shadow coreutils gnused gawk gnugrep
      openssh openssl systemd kbd
    ];
    serviceConfig = {{
      Type = "oneshot";
      ExecStart = "${{pkgs.bash}}/bin/bash /var/lib/hitch/bin/hitch-firstboot";
      StandardOutput = "journal+console";
      StandardError = "journal+console";
    }};
  }};

  systemd.services.hitch-account = {{
    description = "Hitch: create the first user account before the login screen";
    wantedBy = [ "multi-user.target" ];
    after = [ "hitch-firstboot.service" "systemd-user-sessions.service" ];
    before = [ "display-manager.service" "getty@tty1.service" ];
    unitConfig.ConditionPathExists = "/var/lib/hitch/ask-account";
    path = with pkgs; [
      bash util-linux shadow coreutils gnused gawk gnugrep openssl kbd
    ];
    serviceConfig = {{
      Type = "oneshot";
      ExecStart = "${{pkgs.bash}}/bin/bash /var/lib/hitch/bin/hitch-account";
      StandardInput = "tty";
      StandardOutput = "tty";
      StandardError = "tty";
      TTYPath = "/dev/tty1";
      TTYReset = true;
      TTYVHangup = true;
    }};
  }};
}}
"#
    )
}

pub fn configuration_nix(profile: &NixProfile, lang: &str, keyboard: Option<&str>) -> String {
    let locale = if let Some(full) = hitch_core::lang::full_locale(lang) {
        format!("{full}.UTF-8")
    } else if lang.contains('_') {
        format!("{lang}.UTF-8")
    } else {
        "en_US.UTF-8".to_string()
    };
    let kb_block = match keyboard.filter(|k| !k.is_empty()) {
        Some(kb) => {
            format!("  console.keyMap = \"{kb}\";\n  services.xserver.xkb.layout = \"{kb}\";\n")
        }
        None => String::new(),
    };
    let desktop_block = match profile.desktop {
        NixDesktop::Gnome => {
            "\
  services.displayManager.gdm.enable = true;\n\
  services.desktopManager.gnome.enable = true;\n"
        }
        NixDesktop::Kde => {
            "\
  services.displayManager.sddm.enable = true;\n\
  services.displayManager.sddm.wayland.enable = true;\n\
  services.desktopManager.plasma6.enable = true;\n"
        }
        NixDesktop::Xfce => {
            "\
  services.xserver.enable = true;\n\
  services.displayManager.lightdm.enable = true;\n\
  services.xserver.desktopManager.xfce.enable = true;\n"
        }
        NixDesktop::Minimal => "",
    };
    format!(
        r#"{{ lib, pkgs, ... }}:

{{
  imports = [
    ./hardware-configuration.nix
    ./hitch.nix
  ] ++ lib.optional (builtins.pathExists ./hitch-device.nix) ./hitch-device.nix;

  networking.hostName = "hitch";
  networking.networkmanager.enable = true;

  i18n.defaultLocale = "{locale}";
{kb_block}
{desktop_block}
  services.openssh.enable = true;
  services.pipewire = {{
    enable = true;
    alsa.enable = true;
    pulse.enable = true;
  }};

  environment.systemPackages = with pkgs; [
    firefox
    nano
    git
  ];

  system.stateVersion = "{}";
}}
"#,
        profile.channel,
    )
}

fn s(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;

    #[test]
    fn resolves_nixos_profiles_and_generates_config() {
        let p = NixProfile::from_source(Some("nixos-kde@26.05"));
        assert_eq!(p.desktop, NixDesktop::Kde);
        assert_eq!(p.channel, "26.05");
        let cfg = configuration_nix(&p, "de_DE", Some("de"));
        assert!(cfg.contains("plasma6.enable = true"));
        assert!(cfg.contains("i18n.defaultLocale = \"de_DE.UTF-8\""));
        assert!(cfg.contains("console.keyMap = \"de\""));
        assert!(cfg.contains("services.xserver.xkb.layout = \"de\""));
    }

    #[test]
    fn builds_nixos_end_to_end() {
        let mut h = FakeHost::default();
        h.outputs.push((
            "losetup --find --show --partscan /out/os.img".into(),
            "/dev/loop7\n".into(),
        ));
        let req = NixBuild {
            source: Some("nixos@26.05".into()),
            out: PathBuf::from("/out/os.img"),
            work: PathBuf::from("/w"),
            lang: "de_DE".into(),
            keyboard: Some("de".into()),
            kernel_args: vec!["console=ttyS0,115200".into()],
            out_device: false,
        };
        let built = build(&req, &mut h, &mut |_| {}).unwrap();
        assert_eq!(built.system, "NixOS 26.05 (GNOME)");
        assert!(h.ran.iter().any(|c| c.contains("nixos/nix:latest")));
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("nixos-install --root /mnt"))
        );
        assert!(
            h.ran
                .iter()
                .any(|c| c.contains("tune2fs -O metadata_csum_seed /dev/loop7p2"))
        );
    }
}
