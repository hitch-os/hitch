//! The per-drive `hitch/firstboot.conf` file that the writer puts on each drive's
//! EFI partition, read once by `hitch-firstboot` on the drive's first boot.
//!
//! Plain `key=value` lines, so the boot-time script needs no JSON parser and never
//! evaluates anything. Passwords are only ever stored as crypt(3) hashes.

use sha_crypt::{PasswordHasher, ShaCrypt};
use std::fmt::Write as _;

/// Path of the config on the EFI partition, relative to its root.
pub const CONF_PATH: &str = "hitch/firstboot.conf";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FirstbootConf {
    pub hostname: Option<String>,
    pub account: Option<Account>,
    /// IANA time zone, e.g. "Asia/Dhaka" (systems without their own setup stay on UTC).
    pub timezone: Option<String>,
    /// No account given: Hitch asks for it on screen before the login screen
    /// (`account=ask`), for systems whose own first start cannot create one.
    pub ask_account: bool,
    /// Optional UEFI firmware boot-menu label ("This PC only" mode).
    pub boot_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub username: String,
    pub full_name: Option<String>,
    /// A crypt(3) hash such as `$6$...`, from [`hash_password`].
    pub password_hash: String,
    pub admin: bool,
    pub force_password_change: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FirstbootError {
    #[error(
        "username '{0}' must be lowercase letters, digits, '-' or '_', start with a letter or '_', at most 32 characters"
    )]
    Username(String),
    #[error(
        "hostname '{0}' must be letters, digits and '-', at most 63 characters, not starting or ending with '-'"
    )]
    Hostname(String),
    #[error("time zone '{0}' is not a zone name such as Europe/Berlin")]
    Timezone(String),
    #[error("boot label '{0}' may only use letters, digits, spaces, '-', '_', '.', '(' or ')'")]
    BootLabel(String),
    #[error("full name may not contain ':', ',' or line breaks")]
    FullName,
    #[error("password hash is not a crypt(3) hash")]
    Hash,
    #[error("password is empty")]
    EmptyPassword,
    #[error("could not hash the password: {0}")]
    Hashing(String),
    #[error("firstboot.conf: {0}")]
    Malformed(String),
}

/// Hash a password with SHA-512-crypt and a random salt (`$6$...`), which every target
/// distro's `chpasswd -e` accepts.
pub fn hash_password(password: &str) -> Result<String, FirstbootError> {
    if password.is_empty() {
        return Err(FirstbootError::EmptyPassword);
    }
    ShaCrypt::default()
        .hash_password(password.as_bytes())
        .map(|h| h.as_str().to_string())
        .map_err(|e| FirstbootError::Hashing(e.to_string()))
}

pub fn valid_username(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && s.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

pub fn valid_hostname(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn valid_boot_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.trim() == s
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')'))
}

pub fn sanitize_boot_label(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '(' | ')'))
        .take(48)
        .collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn valid_hash(s: &str) -> bool {
    ["$6$", "$5$", "$y$", "$2b$"]
        .iter()
        .any(|p| s.starts_with(p))
        && !s.contains(':')
        && !s.chars().any(char::is_whitespace)
}

impl FirstbootConf {
    /// Render the file, refusing anything the boot-time script would reject.
    pub fn render(&self) -> Result<String, FirstbootError> {
        let mut out = String::from("# Written by Hitch. Read once on first boot, then deleted.\n");
        if let Some(h) = &self.hostname {
            if !valid_hostname(h) {
                return Err(FirstbootError::Hostname(h.clone()));
            }
            writeln!(out, "hostname={h}").unwrap();
        }
        if let Some(z) = &self.timezone {
            if !crate::tz::valid(z) {
                return Err(FirstbootError::Timezone(z.clone()));
            }
            writeln!(out, "timezone={z}").unwrap();
        }
        if let Some(a) = &self.account {
            if !valid_username(&a.username) {
                return Err(FirstbootError::Username(a.username.clone()));
            }
            if !valid_hash(&a.password_hash) {
                return Err(FirstbootError::Hash);
            }
            writeln!(out, "username={}", a.username).unwrap();
            if let Some(n) = &a.full_name {
                if n.contains([':', ',', '\n', '\r']) {
                    return Err(FirstbootError::FullName);
                }
                writeln!(out, "full_name={n}").unwrap();
            }
            writeln!(out, "password_hash={}", a.password_hash).unwrap();
            writeln!(out, "admin={}", yes_no(a.admin)).unwrap();
            writeln!(
                out,
                "force_password_change={}",
                yes_no(a.force_password_change)
            )
            .unwrap();
        } else if self.ask_account {
            out.push_str("account=ask\n");
        }
        if let Some(label) = &self.boot_label {
            if !valid_boot_label(label) {
                return Err(FirstbootError::BootLabel(label.clone()));
            }
            writeln!(out, "boot_label={label}").unwrap();
        }
        Ok(out)
    }
}

impl FirstbootConf {
    /// Parse a rendered file strictly: unknown keys, bad values, a username without a
    /// hash (or the other way round) and files over 4 KiB are all refused.
    pub fn parse(text: &str) -> Result<FirstbootConf, FirstbootError> {
        if text.len() > 4096 {
            return Err(FirstbootError::Malformed(
                "file is larger than 4 KiB".into(),
            ));
        }
        let mut conf = FirstbootConf::default();
        let (mut user, mut hash, mut name) = (None, None, None);
        let (mut admin, mut force) = (false, false);
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                return Err(FirstbootError::Malformed(format!(
                    "line without '=': {line}"
                )));
            };
            match k {
                "hostname" if valid_hostname(v) => conf.hostname = Some(v.to_string()),
                "hostname" => return Err(FirstbootError::Hostname(v.to_string())),
                "timezone" if crate::tz::valid(v) => conf.timezone = Some(v.to_string()),
                "timezone" => return Err(FirstbootError::Timezone(v.to_string())),
                "username" if valid_username(v) => user = Some(v.to_string()),
                "username" => return Err(FirstbootError::Username(v.to_string())),
                "password_hash" if valid_hash(v) => hash = Some(v.to_string()),
                "password_hash" => return Err(FirstbootError::Hash),
                "full_name" if !v.contains([':', ',']) => name = Some(v.to_string()),
                "full_name" => return Err(FirstbootError::FullName),
                "admin" => admin = parse_yes_no(k, v)?,
                "force_password_change" => force = parse_yes_no(k, v)?,
                "account" if v == "ask" => conf.ask_account = true,
                "account" => {
                    return Err(FirstbootError::Malformed("account must be ask".into()));
                }
                "boot_label" if valid_boot_label(v) => conf.boot_label = Some(v.to_string()),
                "boot_label" => return Err(FirstbootError::BootLabel(v.to_string())),
                _ => return Err(FirstbootError::Malformed(format!("unknown key '{k}'"))),
            }
        }
        match (user, hash) {
            (Some(_), Some(_)) if conf.ask_account => {
                return Err(FirstbootError::Malformed(
                    "account=ask cannot come with an account".into(),
                ));
            }
            (Some(username), Some(password_hash)) => {
                conf.account = Some(Account {
                    username,
                    full_name: name,
                    password_hash,
                    admin,
                    force_password_change: force,
                })
            }
            (None, None) => {}
            _ => {
                return Err(FirstbootError::Malformed(
                    "username and password_hash must be given together".into(),
                ));
            }
        }
        Ok(conf)
    }
}

fn parse_yes_no(key: &str, v: &str) -> Result<bool, FirstbootError> {
    match v {
        "yes" => Ok(true),
        "no" => Ok(false),
        _ => Err(FirstbootError::Malformed(format!(
            "{key} must be yes or no"
        ))),
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_salted_sha512_crypt() {
        let a = hash_password("correct horse").unwrap();
        let b = hash_password("correct horse").unwrap();
        assert!(a.starts_with("$6$"));
        assert_ne!(a, b, "each hash gets its own random salt");
        assert!(hash_password("").is_err());
    }

    #[test]
    fn renders_a_full_config() {
        let conf = FirstbootConf {
            ask_account: false,
            timezone: None,
            hostname: Some("lab-3".into()),
            account: Some(Account {
                username: "student".into(),
                full_name: Some("Student Three".into()),
                password_hash: hash_password("pw").unwrap(),
                admin: false,
                force_password_change: true,
            }),
            boot_label: None,
        };
        let text = conf.render().unwrap();
        assert!(text.contains("hostname=lab-3\n"));
        assert!(text.contains("username=student\n"));
        assert!(text.contains("password_hash=$6$"));
        assert!(text.contains("force_password_change=yes\n"));
        assert!(!text.contains("pw\n"), "plain password never written");
    }

    #[test]
    fn rejects_unsafe_values() {
        let mut conf = FirstbootConf {
            ask_account: false,
            timezone: None,
            hostname: Some("bad host".into()),
            account: None,
            boot_label: None,
        };
        assert!(matches!(conf.render(), Err(FirstbootError::Hostname(_))));

        conf.hostname = None;
        conf.account = Some(Account {
            username: "Root;reboot".into(),
            full_name: None,
            password_hash: "$6$x$y".into(),
            admin: true,
            force_password_change: false,
        });
        assert!(matches!(conf.render(), Err(FirstbootError::Username(_))));

        if let Some(a) = conf.account.as_mut() {
            a.username = "ok".into();
            a.password_hash = "plaintext".into();
        }
        assert_eq!(conf.render(), Err(FirstbootError::Hash));
    }

    #[test]
    fn ask_on_screen_is_its_own_line_and_never_comes_with_an_account() {
        let conf = FirstbootConf {
            hostname: Some("lab-3".into()),
            account: None,
            ask_account: true,
            timezone: None,
            boot_label: None,
        };
        let text = conf.render().unwrap();
        assert!(text.contains("account=ask\n"));
        assert_eq!(FirstbootConf::parse(&text).unwrap(), conf);
        assert!(FirstbootConf::parse("account=later\n").is_err());
        assert!(FirstbootConf::parse("account=ask\nusername=a\npassword_hash=$6$s$h\n").is_err());
    }

    #[test]
    fn time_zones_are_names_not_paths() {
        assert!(FirstbootConf::parse("timezone=Europe/Berlin\n").is_ok());
        assert!(matches!(
            FirstbootConf::parse("timezone=../../etc/shadow\n"),
            Err(FirstbootError::Timezone(_))
        ));
        let conf = FirstbootConf {
            timezone: Some("x/../y".into()),
            ..Default::default()
        };
        assert!(matches!(conf.render(), Err(FirstbootError::Timezone(_))));
    }

    /// The boot-time script's own tests, so CI runs them with `cargo test` on Linux.
    #[cfg(unix)]
    #[test]
    fn boot_script_tests_pass() {
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/firstboot/test-firstboot.sh"
        );
        let out = std::process::Command::new("bash")
            .arg(script)
            .output()
            .expect("bash runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    #[test]
    fn parse_round_trips_and_is_strict() {
        let conf = FirstbootConf {
            ask_account: false,
            timezone: Some("Asia/Dhaka".into()),
            hostname: Some("lab-3".into()),
            account: Some(Account {
                username: "student".into(),
                full_name: Some("Student Three".into()),
                password_hash: "$6$salt$hash".into(),
                admin: true,
                force_password_change: false,
            }),
            boot_label: Some("Ubuntu (Hitch)".into()),
        };
        let text = conf.render().unwrap();
        assert_eq!(FirstbootConf::parse(&text).unwrap(), conf);
        assert_eq!(
            FirstbootConf::parse(&text.replace('\n', "\r\n")).unwrap(),
            conf
        );
        assert_eq!(FirstbootConf::parse("").unwrap(), FirstbootConf::default());

        let bad = [
            "evil=$(reboot)\n",
            "hostname=-bad\n",
            "username=Root\npassword_hash=$6$a$b\n",
            "username=student\n",
            "password_hash=$6$a$b\n",
            "username=student\npassword_hash=plain\n",
            "username=student\npassword_hash=$6$a$b\nadmin=maybe\n",
            "boot_label=bad;rm -rf /\n",
            "no equals sign\n",
        ];
        for b in bad {
            assert!(FirstbootConf::parse(b).is_err(), "accepted: {b:?}");
        }
        assert!(FirstbootConf::parse(&"#".repeat(5000)).is_err());
    }
}
