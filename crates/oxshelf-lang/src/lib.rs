//! JSON translation catalogs with BookStack locale and theme fallbacks.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oxblade::engine::RenderBudget;
use oxblade::translate::{JsonTranslator, TranslationLine, Translator as BladeTranslator};
use std::path::Path;

mod locale;
pub use locale::LocaleManager;

/// The number passed to a plural choice.
pub use oxblade::translate::Number;

/// Application-facing translation boundary.
///
/// ```
/// use oxshelf_lang::{Catalogs, Translator};
/// let catalogs = Catalogs::load("crates/oxshelf/lang", None, "en")?;
/// assert_eq!(catalogs.translate("Hello :name", &[("name", "Sam")], None), "Hello Sam");
/// # Ok::<(), oxblade::error::Error>(())
/// ```
pub trait Translator: Send + Sync {
    /// Translates a key and substitutes case-sensitive Laravel placeholders.
    fn translate(&self, key: &str, values: &[(&str, &str)], locale: Option<&str>) -> String;
    /// Chooses a count-based line and replaces its placeholders.
    fn plural(&self, key: &str, count: Number, values: &[(&str, &str)], locale: Option<&str>) -> String;
}

/// Read-once base and ordered override dictionaries.
#[derive(Clone, Debug)]
pub struct Catalogs {
    default: JsonTranslator,
    overrides: Vec<JsonTranslator>,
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
        Self::load_layered(default, theme, locale)
    }

    /// Loads overrides from lowest to highest precedence (modules in folder order, then theme).
    ///
    /// ```no_run
    /// use std::path::Path;
    /// let catalogs = oxshelf_lang::Catalogs::load_layered(
    ///     "crates/oxshelf/lang", [Path::new("themes/example/modules/one/lang"), Path::new("themes/example/lang")], "en",
    /// )?;
    /// # Ok::<(), oxblade::error::Error>(())
    /// ```
    pub fn load_layered<'a>(
        default: impl AsRef<Path>,
        overrides: impl IntoIterator<Item = &'a Path>,
        locale: &str,
    ) -> oxblade::error::Result<Self> {
        Ok(Self {
            default: JsonTranslator::load(default, locale)?,
            overrides: overrides
                .into_iter()
                .map(|path| JsonTranslator::load(path, locale))
                .collect::<Result<_, _>>()?,
        })
    }

    fn find<'a>(&'a self, key: &str, locale: Option<&'a str>) -> Option<(&'a JsonTranslator, &'a str)> {
        let mut name = locale.filter(|s| !s.is_empty()).unwrap_or(self.default.locale());
        loop {
            for dictionary in self.overrides.iter().rev().chain([&self.default]) {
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
    ) -> oxblade::error::Result<TranslationLine> {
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

    fn get_metered(
        &self,
        key: &str,
        replace: &[(&str, &str)],
        locale: Option<&str>,
        max_bytes: usize,
        work: Option<&RenderBudget>,
    ) -> oxblade::error::Result<TranslationLine> {
        let (dictionary, locale) = self
            .find(key, locale)
            .unwrap_or((&self.default, locale.unwrap_or(self.default.locale())));
        dictionary.get_metered(key, replace, Some(locale), max_bytes, work)
    }

    fn choice_metered(
        &self,
        key: &str,
        number: Number,
        replace: &[(&str, &str)],
        locale: Option<&str>,
        max_bytes: usize,
        work: Option<&RenderBudget>,
    ) -> oxblade::error::Result<String> {
        let (dictionary, locale) = self
            .find(key, locale)
            .unwrap_or((&self.default, locale.unwrap_or(self.default.locale())));
        dictionary.choice_metered(key, number, replace, Some(locale), max_bytes, work)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxblade::{engine::Limits, error::ErrorKind};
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
    fn catalog_layers_merge_per_locale_in_bookstack_order() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = tempfile::tempdir()?;
        let base = fixture.path().join("base");
        let a = fixture.path().join("a");
        let z = fixture.path().join("z");
        let theme = fixture.path().join("theme");
        for (path, locale, lines) in [
            (
                &base,
                "fr",
                r#"{"base_only":"base","collision":"base","modules":"base","localized":"French"}"#,
            ),
            (
                &a,
                "fr",
                r#"{"collision":"first","modules":"first","first_only":"first"}"#,
            ),
            (&z, "fr", r#"{"collision":"last","modules":"last"}"#),
            (&theme, "fr", r#"{"collision":"theme"}"#),
            (
                &theme,
                "en",
                r#"{"base_only":"English override","fallback":"English fallback"}"#,
            ),
        ] {
            fs::create_dir_all(path.join(locale))?;
            fs::write(path.join(locale).join("common.json"), lines)?;
        }
        let lang = Catalogs::load_layered(base, [a.as_path(), z.as_path(), theme.as_path()], "fr")?;
        for (key, value) in [
            ("base_only", "base"),
            ("collision", "theme"),
            ("modules", "last"),
            ("first_only", "first"),
            ("localized", "French"),
            ("fallback", "English fallback"),
        ] {
            assert_eq!(lang.translate(&format!("common.{key}"), &[], None), value);
        }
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

    #[test]
    fn metered_get_charges_replacement_work_before_returning_short_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        let theme = tempfile::tempdir()?;
        fs::write(theme.path().join("en.json"), r#"{"short":":discard:discardX"}"#)?;
        let lang = Catalogs::load(base.path(), Some(theme.path()), "en")?;
        let replacements = [("discard", "")];
        assert_eq!(lang.translate("short", &replacements, None), "X");

        let budget = RenderBudget::new(Limits::default()).with_work_limit(1);
        assert!(matches!(
            lang.get_metered("short", &replacements, None, 1, Some(&budget)),
            Err(error) if error.kind == ErrorKind::Limit
        ));
        Ok(())
    }

    #[test]
    fn metered_choice_charges_unselected_plural_branches() -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        fs::write(base.path().join("en.json"), r#"{"books":"X|Many books"}"#)?;
        let lang = Catalogs::load(base.path(), None, "de_informal")?;
        let one = Number::from(1);
        assert_eq!(lang.plural("books", one, &[], None), "X");

        let budget = RenderBudget::new(Limits::default()).with_work_limit(1);
        assert!(matches!(
            lang.choice_metered("books", one, &[], None, 1, Some(&budget)),
            Err(error) if error.kind == ErrorKind::Limit
        ));
        Ok(())
    }
}
