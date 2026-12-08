use crate::files::confined_file;
use oxblade_icons::{Attributes, Error, IconSet, Icons};
use std::{
    borrow::Cow,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

/// SVG registry over trusted BookStack and optional theme directories.
///
/// ```no_run
/// let icons = oxshelf_views::IconRegistry::new("crates/oxshelf/resources/icons", None)?;
/// assert!(icons.render("auth/google", Default::default())?.contains("<svg"));
/// # Ok::<(), oxblade_icons::Error>(())
/// ```
#[derive(Clone)]
pub struct IconRegistry(Icons);

impl IconRegistry {
    /// Registers the base icon folder and an optional theme override folder.
    ///
    /// ```
    /// let icons = oxshelf_views::IconRegistry::new("crates/oxshelf/resources/icons", None)?;
    /// assert!(icons.render("../icon", Default::default()).is_err());
    /// # Ok::<(), oxblade_icons::Error>(())
    /// ```
    pub fn new(base: impl AsRef<Path>, theme: Option<&Path>) -> Result<Self, Error> {
        Self::with_overrides(base, theme)
    }

    pub(crate) fn with_overrides<'a>(
        base: impl AsRef<Path>,
        overrides: impl IntoIterator<Item = &'a Path>,
    ) -> Result<Self, Error> {
        let roots: Vec<PathBuf> = overrides
            .into_iter()
            .map(Path::to_owned)
            .chain([base.as_ref().to_owned()])
            .collect();
        let set = IconSet::from_lookup("default", "", move |key| {
            let path = format!("{key}.svg");
            for root in &roots {
                match confined_file(root, &path).and_then(|file| {
                    const MAX_SVG_BYTES: usize = 256 * 1024;
                    let mut svg = String::new();
                    file.take((MAX_SVG_BYTES + 1) as u64).read_to_string(&mut svg)?;
                    if svg.len() > MAX_SVG_BYTES {
                        return Err(crate::files::invalid_path());
                    }
                    Ok(svg)
                }) {
                    Ok(svg) => return Some(Cow::Owned(svg)),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return None,
                }
            }
            None
        })
        .class("svg-icon");
        Ok(Self(Icons::builder().set(set).build()?))
    }

    /// Renders the named icon with the BookStack defaults and optional extra attributes.
    ///
    /// ```no_run
    /// # let icons = oxshelf_views::IconRegistry::new("crates/oxshelf/resources/icons", None)?;
    /// let html = icons.render("page", oxblade_icons::Attributes::new().set("class", "text-page"))?;
    /// assert!(html.contains("text-page"));
    /// # Ok::<(), oxblade_icons::Error>(())
    /// ```
    pub fn render(&self, name: &str, attrs: Attributes) -> Result<String, Error> {
        if !name.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        }) {
            return Err(Error::InvalidName(name.to_owned()));
        }
        let svg = self.0.svg_with(
            &name.replace('/', "."),
            attrs.set("data-icon", name).set("role", "presentation"),
        )?;
        Ok(svg.to_html())
    }

    pub(crate) fn shared(&self) -> Arc<Icons> {
        Arc::new(self.0.clone())
    }
}
