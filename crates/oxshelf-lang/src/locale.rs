use std::{collections::BTreeMap, sync::LazyLock};

const LOCALES: &[(&str, &str)] = &[
    ("ar", "ar"),
    ("bg", "bg_BG"),
    ("bn", "bn_BD"),
    ("bs", "bs_BA"),
    ("ca", "ca"),
    ("cs", "cs_CZ"),
    ("cy", "cy_GB"),
    ("da", "da_DK"),
    ("de", "de_DE"),
    ("de_informal", "de_DE"),
    ("el", "el_GR"),
    ("en", "en_GB"),
    ("es", "es_ES"),
    ("es_AR", "es_AR"),
    ("et", "et_EE"),
    ("eu", "eu_ES"),
    ("fa", "fa_IR"),
    ("fi", "fi_FI"),
    ("fr", "fr_FR"),
    ("he", "he_IL"),
    ("hr", "hr_HR"),
    ("hu", "hu_HU"),
    ("id", "id_ID"),
    ("is", "is_IS"),
    ("it", "it_IT"),
    ("ja", "ja"),
    ("ka", "ka_GE"),
    ("ko", "ko_KR"),
    ("ku", "ku_TR"),
    ("lt", "lt_LT"),
    ("lv", "lv_LV"),
    ("ne", "ne_NP"),
    ("nb", "nb_NO"),
    ("nl", "nl_NL"),
    ("nn", "nn_NO"),
    ("pl", "pl_PL"),
    ("pt", "pt_PT"),
    ("pt_BR", "pt_BR"),
    ("ro", "ro_RO"),
    ("ru", "ru"),
    ("sk", "sk_SK"),
    ("sl", "sl_SI"),
    ("sq", "sq_AL"),
    ("sr", "sr_RS"),
    ("sv", "sv_SE"),
    ("th", "th_TH"),
    ("tk", "tk_TM"),
    ("tr", "tr_TR"),
    ("uk", "uk_UA"),
    ("uz", "uz_UZ"),
    ("vi", "vi_VN"),
    ("zh_CN", "zh_CN"),
    ("zh_TW", "zh_TW"),
];
const RTL: &[&str] = &["ar", "fa", "he"];

/// BookStack application locales and request language selection.
///
/// ```
/// use oxshelf_lang::LocaleManager;
/// assert_eq!(LocaleManager::resolve_for_guest(Some("fr-FR, fr;q=0.8"), true, "en"), "fr");
/// assert_eq!(LocaleManager::resolve_for_guest(Some("fr-FR"), true, "en"), "en");
/// assert!(LocaleManager::is_rtl("he"));
/// ```
pub struct LocaleManager;

impl LocaleManager {
    /// Returns BookStack catalog names mapped to their best-estimate system locale names.
    pub fn locale_map() -> &'static [(&'static str, &'static str)] {
        LOCALES
    }

    /// Returns the BookStack locales written right-to-left.
    pub fn rtl_locales() -> &'static [&'static str] {
        RTL
    }

    /// Reports whether a BookStack catalog name is written right-to-left.
    pub fn is_rtl(locale: &str) -> bool {
        RTL.contains(&locale)
    }

    /// Matches the highest-weight supplied tag to an app locale, or uses the configured default.
    /// No secondary candidate is synthesized from a regional or script-qualified tag.
    pub fn resolve_for_guest<'a>(
        accept_language: Option<&str>,
        auto_lang_public: bool,
        default_locale: &'a str,
    ) -> &'a str {
        Self::resolve_for_guest_with_session(accept_language, auto_lang_public, None, default_locale)
    }

    /// Negotiates a guest locale, or uses the visitor's session preference if negotiation is disabled.
    pub fn resolve_for_guest_with_session<'a>(
        accept_language: Option<&str>,
        auto_lang_public: bool,
        session_locale: Option<&'a str>,
        default_locale: &'a str,
    ) -> &'a str {
        if !auto_lang_public {
            return Self::resolve_for_user(session_locale, default_locale);
        }
        // Like Symfony's AcceptHeader, later duplicate items replace earlier ones.
        let mut items = BTreeMap::new();
        for (index, item) in accept_language.unwrap_or_default().split(',').enumerate() {
            let mut fields = item.split(';');
            let Some(tag) = fields.next().map(str::trim).filter(|tag| !tag.is_empty()) else {
                continue;
            };
            let quality = fields
                .filter_map(|field| field.split_once('='))
                .filter(|(key, _)| key.trim().eq_ignore_ascii_case("q"))
                .map(|(_, value)| value.trim().trim_matches('"'))
                .next_back()
                .map_or(1.0, |value| {
                    value
                        .parse::<f32>()
                        .ok()
                        .filter(|q| (0.0..=1.0).contains(q))
                        .unwrap_or(0.0)
                });
            items.insert(tag, (index, quality));
        }
        let mut best = None;
        for (tag, (index, quality)) in items {
            let canonical = canonical_locale(tag);
            if let Some((locale, _)) = LOCALES.iter().find(|(key, _)| *key == canonical)
                && best.is_none_or(|(q, i, _)| quality > q || (quality == q && index < i))
            {
                best = Some((quality, index, *locale));
            }
        }
        best.map_or(default_locale, |(_, _, locale)| locale)
    }

    /// Uses an authenticated user's saved locale verbatim, falling back only when absent.
    ///
    /// ```
    /// assert_eq!(oxshelf_lang::LocaleManager::resolve_for_user(Some("de_informal"), "en"), "de_informal");
    /// ```
    pub fn resolve_for_user<'a>(user_lang: Option<&'a str>, default_locale: &'a str) -> &'a str {
        user_lang
            .filter(|lang| !lang.is_empty())
            .unwrap_or(default_locale)
    }
}

fn canonical_locale(tag: &str) -> String {
    // Symfony HttpFoundation 7.4.23 keeps the language, optional script and
    // optional region, dropping variants/extensions without adding fallback tags.
    static TAG: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(r"\A([a-z]{2,3}|i-[a-z]{5,})(?:-([a-z]{4}))?(?:-([a-z]{2}))?(?:-(.+))?\z").ok()
    });
    let tag = tag.to_ascii_lowercase().replace('_', "-");
    let Some(parts) = TAG.as_ref().and_then(|pattern| pattern.captures(&tag)) else {
        return tag;
    };
    let mut name = parts[1].strip_prefix("i-").unwrap_or(&parts[1]).to_owned();
    if let Some(script) = parts.get(2) {
        let (first, rest) = script.as_str().split_at(1);
        name.push('_');
        name.push_str(&first.to_ascii_uppercase());
        name.push_str(rest);
    }
    if let Some(region) = parts.get(3) {
        name.push('_');
        name.push_str(&region.as_str().to_ascii_uppercase());
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_catalog_set_and_rtl_locales() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../oxshelf/lang");
        assert_eq!(LocaleManager::locale_map().len(), 53);
        for (app, iso) in LocaleManager::locale_map() {
            assert!(root.join(app).join("editor.json").is_file(), "{app}");
            assert!(iso.starts_with(app.split('_').next().unwrap_or(app)), "{iso}");
        }
        assert_eq!(LocaleManager::rtl_locales(), ["ar", "fa", "he"]);
        assert!(!LocaleManager::is_rtl("en"));
    }

    #[test]
    fn guests_negotiate_exact_tags_in_quality_and_header_order() {
        for (header, expected) in [
            ("fr-FR", "en"),
            ("fr-FR, fr;q=0.8", "fr"),
            ("en;q=0.3, es-AR;q=0.8, pt-BR;q=0.9", "pt_BR"),
            ("ZH-cn, pt-BR", "zh_CN"),
            ("PT_br;q=0.7, es-ar;q=0.7", "pt_BR"),
            ("zh-Hans-CN, zh-tw;q=0.3", "zh_TW"),
            ("es-AR-u-co-trad", "es_AR"),
            ("unsupported, *", "en"),
            ("fr;q=1, es;q=0.5, fr;q=0.1", "es"),
        ] {
            assert_eq!(
                LocaleManager::resolve_for_guest(Some(header), true, "en"),
                expected,
                "{header}"
            );
        }
        assert_eq!(LocaleManager::resolve_for_guest(Some("fr"), false, "he"), "he");
        assert_eq!(LocaleManager::resolve_for_guest(None, true, "he"), "he");
    }

    #[test]
    fn authenticated_preferences_are_not_negotiated() {
        assert_eq!(
            LocaleManager::resolve_for_user(Some("de_informal"), "en"),
            "de_informal"
        );
        assert_eq!(LocaleManager::resolve_for_user(None, "fr"), "fr");
        assert_eq!(LocaleManager::resolve_for_user(Some(""), "fr"), "fr");
    }
}
