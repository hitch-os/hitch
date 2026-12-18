//! Messages between the GUI and the privileged helper.
//!
//! The helper prints one JSON object per line on stdout. The GUI turns each
//! line into a message for its progress screen.

use crate::Drive;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum HelperEvent {
    /// Answer to `list`.
    Drives { drives: Vec<Drive> },
    /// A write started on a target.
    Started { target: String, total_bytes: u64 },
    /// Periodic progress while writing or verifying.
    Progress {
        target: String,
        phase: Phase,
        done_bytes: u64,
        total_bytes: u64,
        bytes_per_sec: u64,
    },
    /// Target finished writing and (if asked) verifying.
    Finished { target: String, verified: bool },
    /// Target got its own GPT GUIDs and, if given, its firstboot.conf.
    Personalized {
        target: String,
        disk_guid: String,
        firstboot_conf: bool,
        /// The root filesystem's new UUID (absent: it kept the image's, see `fs_uuid_kept`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fs_uuid: Option<String>,
        /// Why the root filesystem kept the image's UUID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fs_uuid_kept: Option<String>,
    },
    /// Systems were added to a drive next to what was on it (`add`); its start menu lists
    /// `menu`, in order.
    Added { target: String, menu: Vec<String> },
    /// A line for the log (what the helper is doing, e.g. making room on a drive).
    Log { line: String },
    /// Something went wrong; the helper exits non-zero after this.
    Error {
        target: Option<String>,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Writing,
    Verifying,
    /// A virtual disk being made from the written raw copy (the app's qemu-img step).
    Converting,
}

/// Messages from the builder (`hitch-build`), one JSON object per line, like the helper's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum BuildEvent {
    /// A new build step started (1-based `index` of `total`).
    Step {
        index: u32,
        total: u32,
        label: String,
    },
    /// Sub-step progress within the current build step (`0..=100`).
    Progress { percent: u8 },
    /// A line of detail for the log view.
    Log { line: String },
    /// The image is ready.
    Done { image: String, size_bytes: u64 },
    /// The build failed; the builder exits non-zero after this.
    Error { message: String },
}

impl BuildEvent {
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).expect("build event serialises")
    }

    pub fn from_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line)
    }
}

impl HelperEvent {
    pub fn to_line(&self) -> String {
        // Serialising these plain types cannot fail.
        serde_json::to_string(self).expect("helper event serialises")
    }

    pub fn from_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personalized_lines_without_a_filesystem_id_still_parse() {
        let old =
            r#"{"event":"personalized","target":"/dev/sdb","disk_guid":"x","firstboot_conf":true}"#;
        match HelperEvent::from_line(old).unwrap() {
            HelperEvent::Personalized {
                fs_uuid,
                fs_uuid_kept,
                ..
            } => {
                assert_eq!((fs_uuid, fs_uuid_kept), (None, None));
            }
            e => panic!("{e:?}"),
        }
        let e = HelperEvent::Personalized {
            target: "/dev/sdb".into(),
            disk_guid: "x".into(),
            firstboot_conf: false,
            fs_uuid: Some("u".into()),
            fs_uuid_kept: None,
        };
        let line = e.to_line();
        assert!(!line.contains("fs_uuid_kept"));
        assert_eq!(HelperEvent::from_line(&line).unwrap(), e);
    }

    #[test]
    fn round_trips_progress() {
        let e = HelperEvent::Progress {
            target: "/dev/sdb".into(),
            phase: Phase::Writing,
            done_bytes: 10,
            total_bytes: 100,
            bytes_per_sec: 5,
        };
        let line = e.to_line();
        assert!(line.contains("\"event\":\"progress\""));
        assert_eq!(HelperEvent::from_line(&line).unwrap(), e);
    }
}
