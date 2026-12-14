//! Linux block-device access without root, through udisks2 and polkit over the system D-Bus.
//!
//! When `hitch-helper` is run as a normal user on Linux, it asks udisks2 to unmount any
//! mounted partitions of the target disk and open the whole disk with `O_EXCL`. Polkit then
//! asks the user for permission on the desktop, instead of running the whole helper as root.
//! If udisks2 is not running (e.g. a minimal server or container), the helper exits with
//! [`UNAVAILABLE_EXIT`] so the GUI can fall back to `pkexec`.

use anyhow::{Context, Result, anyhow, bail};
use hitch_core::Drive;
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::OwnedFd;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.UDisks2";
const ROOT_PATH: &str = "/org/freedesktop/UDisks2";
const BLOCK_IFACE: &str = "org.freedesktop.UDisks2.Block";
const FILESYSTEM_IFACE: &str = "org.freedesktop.UDisks2.Filesystem";
const PARTITION_IFACE: &str = "org.freedesktop.UDisks2.Partition";

/// Exit code when udisks2 is not available on this Linux host; the GUI falls back to `pkexec`.
pub const UNAVAILABLE_EXIT: u8 = 42;

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

/// `/dev/sdb` -> `/org/freedesktop/UDisks2/block_devices/sdb`.
pub fn block_object_path(dev_path: &str) -> Result<String> {
    let Some(name) = dev_path.strip_prefix("/dev/") else {
        bail!("{dev_path} is not a /dev path");
    };
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        bail!("{dev_path} is not a plain block device name");
    }
    Ok(format!("{ROOT_PATH}/block_devices/{name}"))
}

/// Check that the system bus and udisks2 respond (without triggering a polkit prompt).
pub fn check_available() -> Result<()> {
    let conn = Connection::system().context("connecting to the system D-Bus")?;
    conn.call_method(
        Some(SERVICE),
        ROOT_PATH,
        Some("org.freedesktop.DBus.Peer"),
        "Ping",
        &(),
    )
    .context("udisks2 did not answer on the system D-Bus")?;
    Ok(())
}

/// Unmount every mounted filesystem on `drive` and open the whole disk read-write via udisks2.
pub fn unmount_and_open(drive: &Drive) -> Result<File> {
    let conn = Connection::system().context("connecting to the system D-Bus")?;
    let disk_path = block_object_path(&drive.id.0)?;

    // Find every mounted filesystem belonging to this disk (its partitions, or the whole disk
    // itself if unpartitioned) and ask udisks2 to unmount it.
    let reply = conn
        .call_method(
            Some(SERVICE),
            ROOT_PATH,
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .context("listing devices from udisks2")?;
    let objects: ManagedObjects = reply
        .body()
        .deserialize()
        .context("decoding udisks2 object list")?;

    let mut to_unmount: Vec<String> = Vec::new();
    for (obj_path, ifaces) in &objects {
        let p = obj_path.as_str();
        let belongs = p == disk_path
            || ifaces
                .get(PARTITION_IFACE)
                .and_then(|props| props.get("Table"))
                .and_then(|v| <&zbus::zvariant::ObjectPath>::try_from(v).ok())
                .is_some_and(|t| t.as_str() == disk_path);
        if !belongs {
            continue;
        }
        let mounted = ifaces
            .get(FILESYSTEM_IFACE)
            .and_then(|props| props.get("MountPoints"))
            .and_then(|v| <Vec<Vec<u8>>>::try_from(v.clone()).ok())
            .is_some_and(|mps| !mps.is_empty());
        if mounted {
            to_unmount.push(p.to_string());
        }
    }
    to_unmount.sort();
    let empty: HashMap<&str, Value<'_>> = HashMap::new();
    for p in to_unmount {
        conn.call_method(
            Some(SERVICE),
            p.as_str(),
            Some(FILESYSTEM_IFACE),
            "Unmount",
            &(&empty,),
        )
        .map_err(|e| {
            friendly_dbus_error(e, &format!("unmounting a partition on {}", drive.id.0))
        })?;
    }

    let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
    opts.insert("flags", Value::I32(libc::O_EXCL));
    let open = conn.call_method(
        Some(SERVICE),
        disk_path.as_str(),
        Some(BLOCK_IFACE),
        "OpenDevice",
        &("rw", &opts),
    );
    let reply = match open {
        Ok(r) => r,
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" =>
        {
            conn.call_method(
                Some(SERVICE),
                disk_path.as_str(),
                Some(BLOCK_IFACE),
                "OpenForRestore",
                &(&empty,),
            )
            .map_err(|e| friendly_dbus_error(e, &format!("opening {}", drive.id.0)))?
        }
        Err(e) => return Err(friendly_dbus_error(e, &format!("opening {}", drive.id.0))),
    };
    let zfd: zbus::zvariant::OwnedFd = reply
        .body()
        .deserialize()
        .context("reading file descriptor from udisks2")?;
    Ok(File::from(OwnedFd::from(zfd)))
}

/// Ask udisks2 to re-read the disk's partition table after writing. Best effort.
pub fn rescan(drive: &Drive) {
    let Ok(disk_path) = block_object_path(&drive.id.0) else {
        return;
    };
    let Ok(conn) = Connection::system() else {
        return;
    };
    let empty: HashMap<&str, Value<'_>> = HashMap::new();
    let _ = conn.call_method(
        Some(SERVICE),
        disk_path.as_str(),
        Some(BLOCK_IFACE),
        "Rescan",
        &(&empty,),
    );
}

fn friendly_dbus_error(err: zbus::Error, action: &str) -> anyhow::Error {
    if let zbus::Error::MethodError(name, msg, _) = &err {
        let n = name.as_str();
        if n == "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed"
            || n == "org.freedesktop.UDisks2.Error.NotAuthorized"
            || n == "org.freedesktop.UDisks2.Error.NotAuthorizedCanObtain"
        {
            return anyhow!("Permission to write drives was not given.");
        }
        if let Some(m) = msg {
            return anyhow!("{action}: {m}");
        }
    }
    anyhow!(err).context(action.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_dev_paths_to_udisks2_objects() {
        assert_eq!(
            block_object_path("/dev/sdb").unwrap(),
            "/org/freedesktop/UDisks2/block_devices/sdb"
        );
        assert_eq!(
            block_object_path("/dev/nvme0n1").unwrap(),
            "/org/freedesktop/UDisks2/block_devices/nvme0n1"
        );
        assert!(block_object_path("/dev/").is_err());
        assert!(block_object_path("/dev/disk/by-id/foo").is_err());
        assert!(block_object_path("sdb").is_err());
    }
}
