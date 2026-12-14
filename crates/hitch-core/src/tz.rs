//! Time zones: the IANA names a drive can be set to (generated from tzdata: UTC and the
//! canonical Area/City names, no backward-compatible aliases).

use std::sync::OnceLock;

const LIST: &str = include_str!("timezones.txt");

/// Every time zone offered, "UTC" first, then alphabetical.
pub fn all() -> &'static [&'static str] {
    static ZONES: OnceLock<Vec<&'static str>> = OnceLock::new();
    ZONES.get_or_init(|| LIST.lines().filter(|l| !l.is_empty()).collect())
}

/// The listed name equal to `name`, if any (so callers can keep a `&'static str`).
pub fn find(name: &str) -> Option<&'static str> {
    all().iter().copied().find(|z| *z == name)
}

/// Whether `name` looks like an IANA zone name: what firstboot.conf accepts. The drive
/// still checks that its own tzdata has it.
pub fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.split('/').count() <= 3
        && name.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sound() {
        assert_eq!(all()[0], "UTC");
        assert!(all().len() > 300);
        assert!(all().iter().all(|z| valid(z)), "every listed zone is valid");
        assert_eq!(find("Asia/Dhaka"), Some("Asia/Dhaka"));
        assert_eq!(find("Asia/Calcutta"), None, "aliases are left out");
    }

    #[test]
    fn names_are_checked() {
        assert!(valid("America/Argentina/Buenos_Aires"));
        assert!(valid("Etc/GMT+5"));
        assert!(!valid("../../etc/passwd"));
        assert!(!valid("Europe/../../x"));
        assert!(!valid("Europe/Berlin;reboot"));
        assert!(!valid(""));
    }
}
