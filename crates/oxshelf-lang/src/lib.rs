//! JSON translation catalogs with BookStack locale and theme fallbacks.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oxblade::translate::{JsonTranslator, Translator as BladeTranslator};
use std::path::Path;

/// The number passed to a plural choice.
pub use oxblade::translate::Number;

/// Application-facing translation boundary.
///
/// ```
/// use oxshelf_lang::{Catalogs, Translator};
/// let catalogs = Catalogs::load("lang", None, "en")?;
/// assert_eq!(catalogs.translate("Hello :name", &[("name", "Sam")], None), "Hello Sam");
/// # Ok::<(), oxblade::error::Error>(())
/// ```
pub trait Translator: Send + Sync {
    /// Translates a key and substitutes case-sensitive Laravel placeholders.
    fn translate(&self, key: &str, values: &[(&str, &str)], locale: Option<&str>) -> String;
    /// Chooses a count-based line and replaces its placeholders.
    fn plural(&self, key: &str, count: Number, values: &[(&str, &str)], locale: Option<&str>) -> String;
}

/// Read-once default and optional theme dictionaries.
#[derive(Clone, Debug)]
pub struct Catalogs {
    default: JsonTranslator,
    theme: Option<JsonTranslator>,
}

impl Catalogs {
    /// Loads `lang` and an optional `themes/<theme>/lang` directory.
    ///
    /// Lookup tries theme then base for each locale, from most specific to
    /// least specific, then English. Invalid JSON fails loading.
    pub fn load(
        default: impl AsRef<Path>,
        theme: Option<&Path>,
        locale: &str,
    ) -> oxblade::error::Result<Self> {
        Ok(Self {
            default: JsonTranslator::load(default, locale)?,
            theme: theme.map(|path| JsonTranslator::load(path, locale)).transpose()?,
        })
    }

    fn find<'a>(&'a self, key: &str, locale: Option<&'a str>) -> Option<(&'a JsonTranslator, &'a str)> {
        let mut name = locale.filter(|s| !s.is_empty()).unwrap_or(self.default.locale());
        loop {
            for dictionary in self.theme.iter().chain([&self.default]) {
                if dictionary.contains_line(key, Some(name)) {
                    return Some((dictionary, name));
                }
            }
            if let Some((parent, _)) = name
                .rsplit_once(['_', '-'])
                .filter(|(parent, _)| !parent.is_empty())
            {
                name = parent;
            } else if name != "en" {
                name = "en";
            } else {
                return None;
            }
        }
    }
}

impl Translator for Catalogs {
    fn translate(&self, key: &str, values: &[(&str, &str)], locale: Option<&str>) -> String {
        BladeTranslator::get(self, key, values, locale)
    }

    fn plural(&self, key: &str, count: Number, values: &[(&str, &str)], locale: Option<&str>) -> String {
        BladeTranslator::choice(self, key, count, values, locale)
    }
}

impl BladeTranslator for Catalogs {
    fn has(&self, key: &str, locale: Option<&str>) -> bool {
        self.find(key, locale).is_some()
    }

    fn get(&self, key: &str, replace: &[(&str, &str)], locale: Option<&str>) -> String {
        let (dictionary, locale) = self
            .find(key, locale)
            .unwrap_or((&self.default, locale.unwrap_or(self.default.locale())));
        dictionary.get(key, replace, Some(locale))
    }

    fn choice(&self, key: &str, number: Number, replace: &[(&str, &str)], locale: Option<&str>) -> String {
        let (dictionary, locale) = self
            .find(key, locale)
            .unwrap_or((&self.default, locale.unwrap_or(self.default.locale())));
        dictionary.choice(key, number, replace, Some(locale))
    }

    fn get_for_template(
        &self,
        key: &str,
        replace: &[(&str, &str)],
        locale: Option<&str>,
        max_bytes: usize,
    ) -> oxblade::error::Result<oxblade::translate::TranslationLine> {
        let (dictionary, locale) = self
            .find(key, locale)
            .unwrap_or((&self.default, locale.unwrap_or(self.default.locale())));
        dictionary.get_for_template(key, replace, Some(locale), max_bytes)
    }

    fn choice_for_template(
        &self,
        key: &str,
        number: Number,
        replace: &[(&str, &str)],
        locale: Option<&str>,
        max_bytes: usize,
    ) -> oxblade::error::Result<String> {
        let (dictionary, locale) = self
            .find(key, locale)
            .unwrap_or((&self.default, locale.unwrap_or(self.default.locale())));
        dictionary.choice_for_template(key, number, replace, Some(locale), max_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn theme_locale_and_nested_catalogs() -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        let theme = tempfile::tempdir()?;
        for (root, locale, lines) in [
            (
                base.path(),
                "de",
                r#"{"save":"Speichern","menu":{"edit":"Bearbeiten"}}"#,
            ),
            (base.path(), "en", r#"{"fallback":"Hi :name :Name :NAME"}"#),
            (theme.path(), "de", r#"{"save":"Sichern"}"#),
        ] {
            let folder = root.join(locale);
            fs::create_dir(&folder)?;
            fs::write(folder.join("common.json"), lines)?;
        }
        let lang = Catalogs::load(base.path(), Some(theme.path()), "de_informal")?;
        assert_eq!(lang.translate("common.save", &[], None), "Sichern");
        assert_eq!(lang.translate("common.menu.edit", &[], None), "Bearbeiten");
        assert_eq!(
            lang.translate("common.fallback", &[("name", "sam")], None),
            "Hi sam Sam SAM"
        );
        assert_eq!(lang.translate("missing", &[], None), "missing");
        assert!(BladeTranslator::get_for_template(&lang, "common.save", &[], None, 2).is_err());
        Ok(())
    }

    #[test]
    fn choice_ranges_and_plural_fallback() -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        fs::write(
            base.path().join("en.json"),
            r#"{"units":"{0} None|[1,19] :count small|[20,*] :count large","books":"Book|Books"}"#,
        )?;
        let lang = Catalogs::load(base.path(), None, "de_informal")?;
        for (n, line) in [(0, "None"), (1, "1 small"), (19, "19 small"), (20, "20 large")] {
            assert_eq!(lang.plural("units", Number::from(n), &[], None), line);
        }
        assert_eq!(lang.plural("books", Number::from(2), &[], None), "Books");
        Ok(())
    }
}
