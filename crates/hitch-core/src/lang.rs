//! The languages Hitch offers: the system's locale, its keyboard, and the code Ubuntu-family
//! ISOs use for language layers and packs (`language-pack-de`, `minimal.de.squashfs`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// In the language itself, as the picker shows it.
    pub name: &'static str,
    /// glibc locale without the encoding, e.g. `de_DE` (UTF-8 is always added).
    pub locale: &'static str,
    /// XKB layouts for `/etc/default/keyboard`. Languages written in another script also get
    /// `us` first, so usernames and passwords can still be typed (Alt+Shift switches).
    pub keyboard: &'static str,
}

const fn l(name: &'static str, locale: &'static str, keyboard: &'static str) -> Language {
    Language {
        name,
        locale,
        keyboard,
    }
}

/// English (US) first: it is the default.
pub const LANGUAGES: &[Language] = &[
    l("English (US)", "en_US", "us"),
    l("English (UK)", "en_GB", "gb"),
    l("العربية", "ar_EG", "us,ara"),
    l("বাংলা", "bn_BD", "us,bd"),
    l("Čeština", "cs_CZ", "cz"),
    l("Dansk", "da_DK", "dk"),
    l("Deutsch", "de_DE", "de"),
    l("Ελληνικά", "el_GR", "us,gr"),
    l("Español", "es_ES", "es"),
    l("Suomi", "fi_FI", "fi"),
    l("Français", "fr_FR", "fr"),
    l("हिन्दी", "hi_IN", "us,in"),
    l("Magyar", "hu_HU", "hu"),
    l("Bahasa Indonesia", "id_ID", "us"),
    l("Italiano", "it_IT", "it"),
    l("日本語", "ja_JP", "jp"),
    l("한국어", "ko_KR", "kr"),
    l("Norsk bokmål", "nb_NO", "no"),
    l("Nederlands", "nl_NL", "us"),
    l("Polski", "pl_PL", "pl"),
    l("Português (Brasil)", "pt_BR", "br"),
    l("Português", "pt_PT", "pt"),
    l("Русский", "ru_RU", "us,ru"),
    l("Svenska", "sv_SE", "se"),
    l("Türkçe", "tr_TR", "tr"),
    l("Українська", "uk_UA", "us,ua"),
    l("Tiếng Việt", "vi_VN", "us"),
    l("简体中文", "zh_CN", "us"),
    l("繁體中文", "zh_TW", "us"),
];

impl std::fmt::Display for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

impl Language {
    pub fn by_locale(locale: &str) -> Option<&'static Language> {
        LANGUAGES.iter().find(|l| l.locale == locale)
    }

    /// The code in package and layer names: `de` for `de_DE`.
    pub fn pack_code(&self) -> &'static str {
        pack_code(self.locale)
    }
}

/// The language-pack code for a locale (`de_DE` → `de`, `zh_CN` → `zh-hans`); a bare code
/// (`en`) is returned as it is.
pub fn pack_code(locale: &str) -> &str {
    match locale {
        "zh_CN" | "zh_SG" => "zh-hans",
        "zh_TW" | "zh_HK" => "zh-hant",
        _ => locale.split('_').next().unwrap_or(locale),
    }
}

/// The full locale for `--lang`, which takes `de_DE` or a bare `de` (the first listed locale
/// of that language; `en` is `en_US`).
pub fn full_locale(lang: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find(|l| l.locale == lang)
        .or_else(|| LANGUAGES.iter().find(|l| l.pack_code() == lang))
        .map(|l| l.locale)
}

/// Whether `s` is safe as a locale or XKB layout list (it ends up in config files and
/// command lines): letters, digits, `_`, `-`, `,` only.
pub fn is_plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ','))
}

/// `/etc/default/keyboard` for these XKB layouts. Several layouts switch with Alt+Shift.
pub fn keyboard_file(layouts: &str) -> String {
    let options = if layouts.contains(',') {
        "grp:alt_shift_toggle"
    } else {
        ""
    };
    format!(
        "# Written by Hitch.\nXKBMODEL=\"pc105\"\nXKBLAYOUT=\"{layouts}\"\nXKBVARIANT=\"\"\n\
         XKBOPTIONS=\"{options}\"\nBACKSPACE=\"guess\"\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_is_well_formed() {
        assert_eq!(LANGUAGES[0].locale, "en_US");
        for l in LANGUAGES {
            assert!(is_plain(l.locale) && is_plain(l.keyboard), "{l:?}");
            assert_eq!(Language::by_locale(l.locale), Some(l));
        }
        let mut locales: Vec<_> = LANGUAGES.iter().map(|l| l.locale).collect();
        locales.sort();
        locales.dedup();
        assert_eq!(locales.len(), LANGUAGES.len());
    }

    #[test]
    fn codes_and_locales() {
        assert_eq!(pack_code("de_DE"), "de");
        assert_eq!(pack_code("pt_BR"), "pt");
        assert_eq!(pack_code("zh_TW"), "zh-hant");
        assert_eq!(pack_code("en"), "en");
        assert_eq!(full_locale("en"), Some("en_US"));
        assert_eq!(full_locale("de"), Some("de_DE"));
        assert_eq!(full_locale("pt_PT"), Some("pt_PT"));
        assert_eq!(full_locale("xx"), None);
        assert!(!is_plain("de; rm -rf /"));
        assert!(!is_plain("de\"x"));
    }

    #[test]
    fn keyboards() {
        assert!(keyboard_file("de").contains("XKBLAYOUT=\"de\"\nXKBVARIANT=\"\"\nXKBOPTIONS=\"\""));
        assert!(keyboard_file("us,ru").contains("XKBOPTIONS=\"grp:alt_shift_toggle\""));
    }
}
