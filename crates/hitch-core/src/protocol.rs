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
