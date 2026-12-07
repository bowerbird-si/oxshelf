use crate::{files::confined_file, loader::valid_view};
use oxshelf_core::theming::{ViewBlock, ViewBlockManager};
use serde::Deserialize;
use std::{collections::BTreeMap, io, path::Path};

const MANIFEST: &str = "oxshelf-theme.json";
pub(crate) const UNWRAPPED: &str = "@oxshelf-original:";

/// Priority-ordered templates inserted around a named include.
///
/// ```
/// use oxshelf_views::ThemeViews;
/// let mut views = ThemeViews::default();
/// views.render_before("common.footer", "custom.banner", 10)?;
/// views.render_after("common.footer", "custom.links", 50)?;
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Default)]
pub struct ThemeViews {
    before: Adjacent,
    after: Adjacent,
    pub(crate) blocks: ViewBlockManager,
}

type Adjacent = BTreeMap<String, Vec<(String, i32)>>;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Manifest {
    render_before: Vec<Registration>,
    render_after: Vec<Registration>,
    view_blocks: Vec<ViewBlock>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    target_view: String,
    local_view: String,
    #[serde(default = "priority")]
    priority: i32,
}

fn priority() -> i32 {
    50
}

impl ThemeViews {
    /// Registers a view before the target, with lower priorities rendered first.
    pub fn render_before(&mut self, target: &str, local: &str, priority: i32) -> io::Result<()> {
        Self::register(&mut self.before, target, local, priority)
    }

    /// Registers a view after the target, with lower priorities rendered first.
    pub fn render_after(&mut self, target: &str, local: &str, priority: i32) -> io::Result<()> {
        Self::register(&mut self.after, target, local, priority)
    }

    fn register(map: &mut Adjacent, target: &str, local: &str, priority: i32) -> io::Result<()> {
        if !valid_view(target) || !valid_view(local) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid adjacent view name",
            ));
        }
        let entries = map.entry(target.to_owned()).or_default();
        if let Some((_, current)) = entries.iter_mut().find(|(name, _)| name == local) {
            *current = priority;
        } else {
            entries.push((local.to_owned(), priority));
        }
        Ok(())
    }

    /// Registers a custom layout block with a logical template name.
    pub fn register_block(&mut self, block: ViewBlock) -> io::Result<()> {
        if !valid_view(&block.template) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid view block template name",
            ));
        }
        self.blocks.register(block)
    }

    /// Validates the syntax and registrations of an `oxshelf-theme.json` manifest.
    pub fn parse_manifest(reader: impl io::Read) -> io::Result<Self> {
        let mut registry = Self::default();
        registry.merge_manifest(reader)?;
        Ok(registry)
    }

    pub(crate) fn load(roots: impl IntoIterator<Item = impl AsRef<Path>>) -> io::Result<Self> {
        let mut registry = Self::default();
        for root in roots {
            match confined_file(root.as_ref(), MANIFEST) {
                Ok(file) => registry.merge_manifest(io::BufReader::new(file))?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(registry)
    }

    fn merge_manifest(&mut self, reader: impl io::Read) -> io::Result<()> {
        let manifest: Manifest = serde_json::from_reader(reader).map_err(io::Error::other)?;
        for entry in manifest.render_before {
            self.render_before(&entry.target_view, &entry.local_view, entry.priority)?;
        }
        for entry in manifest.render_after {
            self.render_after(&entry.target_view, &entry.local_view, entry.priority)?;
        }
        for block in manifest.view_blocks {
            self.register_block(block)?;
        }
        Ok(())
    }

    pub(crate) fn has(&self, view: &str) -> bool {
        self.before.contains_key(view) || self.after.contains_key(view)
    }

    pub(crate) fn validate(&self, mut exists: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
        for (name, _) in self.before.values().chain(self.after.values()).flatten() {
            exists(name)?;
        }
        for (location, _) in
            ViewBlockManager::get_named_locations("default").chain([("home-non-default", "")])
        {
            for block in self.blocks.custom(location) {
                exists(&block.template)?;
            }
        }
        Ok(())
    }

    pub(crate) fn wrap(&self, view: &str) -> String {
        let ordered = |set: &Adjacent| {
            let mut entries: Vec<_> = set.get(view).into_iter().flatten().collect();
            entries.sort_by_key(|(_, priority)| *priority);
            entries
                .into_iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>()
        };
        ordered(&self.before)
            .into_iter()
            .chain(std::iter::once(view.to_owned()))
            .chain(ordered(&self.after))
            .map(|name| format!("@include('{UNWRAPPED}{name}')"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}
