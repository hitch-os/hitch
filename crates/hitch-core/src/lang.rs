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

/// A keyboard layout to offer apart from the language's own (e.g. English with a German
/// keyboard).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keyboard {
    pub name: &'static str,
    /// XKB layouts, as in [`Language::keyboard`].
    pub layouts: &'static str,
}

impl std::fmt::Display for Keyboard {
    /// "German keyboard": beside the language picker it must not read as a second language.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} keyboard", self.name)
    }
}

const fn k(name: &'static str, layouts: &'static str) -> Keyboard {
    Keyboard { name, layouts }
}

/// Keyboards offered, by name in English (layout names are what people look for).
pub const KEYBOARDS: &[Keyboard] = &[
    k("English (US)", "us"),
    k("English (UK)", "gb"),
    k("Arabic", "us,ara"),
    k("Bangla", "us,bd"),
    k("Belgian", "be"),
    k("Canadian French", "ca"),
    k("Czech", "cz"),
    k("Danish", "dk"),
    k("Finnish", "fi"),
    k("French", "fr"),
    k("German", "de"),
    k("Greek", "us,gr"),
    k("Hindi", "us,in"),
    k("Hungarian", "hu"),
    k("Italian", "it"),
    k("Japanese", "jp"),
    k("Korean", "kr"),
    k("Norwegian", "no"),
    k("Polish", "pl"),
    k("Portuguese", "pt"),
    k("Portuguese (Brazil)", "br"),
    k("Russian", "us,ru"),
    k("Spanish", "es"),
    k("Spanish (Latin America)", "latam"),
    k("Swedish", "se"),
    k("Swiss", "ch"),
    k("Turkish", "tr"),
    k("Ukrainian", "us,ua"),
];

/// The listed keyboard with these layouts, if any.
pub fn keyboard(layouts: &str) -> Option<Keyboard> {
    KEYBOARDS.iter().copied().find(|k| k.layouts == layouts)
}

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

/// The same layouts for X11 and Wayland login screens and sessions that read the
/// system keymap (`/etc/X11/xorg.conf.d/00-keyboard.conf`, as `localectl set-x11-keymap`
/// writes it): SDDM and LightDM greeters ignore `/etc/default/keyboard`.
pub fn x11_keyboard_file(layouts: &str) -> String {
    let options = if layouts.contains(',') {
        "\n        Option \"XkbOptions\" \"grp:alt_shift_toggle\""
    } else {
        ""
    };
    format!(
        "# Written by Hitch.\nSection \"InputClass\"\n        Identifier \"system-keyboard\"\n        \
         MatchIsKeyboard \"on\"\n        Option \"XkbLayout\" \"{layouts}\"\n        \
         Option \"XkbModel\" \"pc105\"{options}\nEndSection\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_keyboard_names_the_layouts() {
        let f = x11_keyboard_file("us,bd");
        assert!(f.contains("Option \"XkbLayout\" \"us,bd\"\n"));
        assert!(f.contains("grp:alt_shift_toggle"));
        assert!(f.ends_with("EndSection\n"));
        assert!(!x11_keyboard_file("de").contains("XkbOptions"));
    }

    #[test]
    fn every_language_has_its_keyboard_listed() {
        for l in LANGUAGES {
            assert!(keyboard(l.keyboard).is_some(), "{}", l.keyboard);
        }
        assert!(KEYBOARDS.iter().all(|k| is_plain(k.layouts)));
    }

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
