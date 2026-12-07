use crate::settings::SettingsRepo;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

type Block = (&'static str, &'static str);
type Defaults = &'static [(&'static str, &'static [Block])];
type Layout = BTreeMap<String, Vec<String>>;

const LOCATIONS: &[(&str, &str, Defaults)] = &[
    (
        "home-default",
        "common.homepage",
        &[
            (
                "left",
                &[
                    ("builtin_home-recent-drafts", "entities.my_recent_drafts"),
                    (
                        "builtin_home-recently-viewed-or-recent-books",
                        "entities.my_recently_viewed",
                    ),
                ],
            ),
            (
                "center",
                &[
                    (
                        "builtin_home-top-favourites",
                        "entities.my_most_viewed_favourites",
                    ),
                    (
                        "builtin_home-recently-updated-pages",
                        "entities.recently_updated_pages",
                    ),
                ],
            ),
            (
                "right",
                &[("builtin_home-recent-activity", "entities.recent_activity")],
            ),
        ],
    ),
    (
        "home-non-default",
        "common.homepage",
        &[
            (
                "left",
                &[
                    ("builtin_home-recent-drafts", "entities.my_recent_drafts"),
                    (
                        "builtin_home-top-favourites",
                        "entities.my_most_viewed_favourites",
                    ),
                    (
                        "builtin_home-recently-viewed-or-recent-books",
                        "entities.my_recently_viewed",
                    ),
                    (
                        "builtin_home-recently-updated-pages",
                        "entities.recently_updated_pages",
                    ),
                    ("builtin_home-recent-activity", "entities.recent_activity"),
                ],
            ),
            ("right", &[("builtin_home-actions", "common.actions")]),
        ],
    ),
    (
        "shelves-index",
        "entities.shelves",
        &[
            (
                "left",
                &[
                    ("builtin_shelves-index-recents", "entities.recently_viewed"),
                    ("builtin_shelves-index-popular", "entities.shelves_popular"),
                    ("builtin_shelves-index-new", "entities.shelves_new"),
                ],
            ),
            ("right", &[("builtin_shelves-index-actions", "common.actions")]),
        ],
    ),
    (
        "shelves-show",
        "entities.shelf",
        &[
            (
                "left",
                &[
                    ("builtin_shelves-show-tags", "entities.tags"),
                    ("builtin_shelves-show-details", "common.details"),
                    ("builtin_shelves-show-activity", "entities.recent_activity"),
                ],
            ),
            ("right", &[("builtin_shelves-show-actions", "common.actions")]),
        ],
    ),
    (
        "books-index",
        "entities.books",
        &[
            (
                "left",
                &[
                    ("builtin_books-index-recents", "entities.recently_viewed"),
                    ("builtin_books-index-popular", "entities.books_popular"),
                    ("builtin_books-index-new", "entities.books_new"),
                ],
            ),
            ("right", &[("builtin_books-index-actions", "common.actions")]),
        ],
    ),
    (
        "books-show",
        "entities.book",
        &[
            (
                "left",
                &[
                    ("builtin_books-show-search-form", "common.search"),
                    ("builtin_books-show-tags", "entities.tags"),
                    ("builtin_books-show-shelves", "entities.shelves"),
                    ("builtin_books-show-activity", "entities.recent_activity"),
                ],
            ),
            (
                "right",
                &[
                    ("builtin_books-show-details", "common.details"),
                    ("builtin_books-show-actions", "common.actions"),
                ],
            ),
        ],
    ),
    (
        "chapters-show",
        "entities.chapter",
        &[
            (
                "left",
                &[
                    ("builtin_chapters-show-search-form", "common.search"),
                    ("builtin_chapters-show-tags", "entities.tags"),
                    ("builtin_chapters-show-book-tree", "entities.books_navigation"),
                ],
            ),
            (
                "right",
                &[
                    ("builtin_chapters-show-details", "common.details"),
                    ("builtin_chapters-show-actions", "common.actions"),
                ],
            ),
        ],
    ),
    (
        "pages-show",
        "entities.page",
        &[
            (
                "left",
                &[
                    ("builtin_pages-show-tags", "entities.tags"),
                    ("builtin_pages-show-attachments", "entities.pages_attachments"),
                    ("builtin_pages-show-page-nav", "entities.pages_navigation"),
                    ("builtin_pages-show-book-tree", "entities.books_navigation"),
                ],
            ),
            (
                "right",
                &[
                    ("builtin_pages-show-details", "common.details"),
                    ("builtin_pages-show-actions", "common.actions"),
                ],
            ),
        ],
    ),
];

/// Default blocks and preference resolution for BookStack's configurable layouts.
///
/// ```
/// use oxshelf_core::theming::ViewBlockManager;
/// assert_eq!(ViewBlockManager::get_named_locations("default").count(), 7);
/// assert!(ViewBlockManager::positions("home-default").any(|position| position == "center"));
/// ```
#[derive(Clone, Default)]
pub struct ViewBlockManager(Vec<ViewBlock>);

/// A theme-provided partial and its default layout position.
#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewBlock {
    /// Stable ID, unique within the location.
    pub id: String,
    /// Layout location, such as `pages-show`.
    pub location: String,
    /// Default column, or `unused` for an opt-in block.
    pub default_position: String,
    /// Translation key or label shown in the editor.
    pub label: String,
    /// Logical name of a confined OxBlade template.
    pub template: String,
}

impl ViewBlockManager {
    fn defaults(location: &str) -> Defaults {
        LOCATIONS
            .iter()
            .find(|row| row.0 == location)
            .map_or(&[], |row| row.2)
    }

    /// Lists location IDs and their translation keys, hiding the inactive home layout.
    pub fn get_named_locations(homepage_type: &str) -> impl Iterator<Item = (&'static str, &'static str)> {
        let hidden = if homepage_type == "default" {
            "home-non-default"
        } else {
            "home-default"
        };
        LOCATIONS
            .iter()
            .filter(move |row| row.0 != hidden)
            .map(|row| (row.0, row.1))
    }

    /// Returns positions in layout order, including the hidden "unused" position.
    pub fn positions(location: &str) -> impl Iterator<Item = &'static str> {
        let defaults = Self::defaults(location);
        defaults
            .iter()
            .map(|(position, _)| *position)
            .chain((!defaults.is_empty()).then_some("unused"))
    }

    /// Registers a block for an existing layout location.
    pub fn register(&mut self, block: ViewBlock) -> std::io::Result<()> {
        if block.id.is_empty()
            || block.id.len() > 96
            || !block
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || block.label.trim().is_empty()
            || !Self::positions(&block.location).any(|p| p == block.default_position)
            || self.label(&block.location, &block.id).is_some()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "invalid or duplicate view block {:?} for {:?}",
                    block.id, block.location
                ),
            ));
        }
        self.0.push(block);
        Ok(())
    }

    /// Lists custom blocks registered for a location, in registration order.
    pub fn custom<'a>(&'a self, location: &'a str) -> impl Iterator<Item = &'a ViewBlock> {
        self.0.iter().filter(move |block| block.location == location)
    }

    /// Gets the translation key or label for a registered block ID.
    pub fn label(&self, location: &str, id: &str) -> Option<&str> {
        Self::defaults(location)
            .iter()
            .flat_map(|(_, blocks)| *blocks)
            .find_map(|&(block, label)| (block == id).then_some(label))
            .or_else(|| {
                self.0
                    .iter()
                    .find(|block| block.location == location && block.id == id)
                    .map(|block| block.label.as_str())
            })
    }

    /// Discards unknown positions and IDs, accepting sparse PHP arrays stored as numeric objects.
    pub fn validate(&self, location: &str, submitted: &Value) -> BTreeMap<String, Vec<String>> {
        Self::positions(location)
            .filter_map(|position| {
                let value = submitted.get(position)?;
                let ids: Vec<_> = match value {
                    Value::Array(values) => values.iter().collect(),
                    Value::Object(values) => {
                        let mut ordered: Vec<_> = values
                            .iter()
                            .filter_map(|(key, value)| Some((key.parse::<i64>().ok()?, value)))
                            .collect();
                        ordered.sort_by_key(|(index, _)| *index);
                        ordered.into_iter().map(|(_, value)| value).collect()
                    }
                    _ => return None,
                };
                Some((
                    position.to_owned(),
                    ids.into_iter()
                        .filter_map(Value::as_str)
                        .filter(|id| self.label(location, id).is_some())
                        .map(str::to_owned)
                        .collect(),
                ))
            })
            .collect()
    }

    /// Applies user moves and ordering, then restores unmentioned blocks to their default positions.
    /// If an ID occurs twice, the first valid position wins.
    pub fn resolve(
        &self,
        location: &str,
        preferences: &BTreeMap<String, Vec<String>>,
    ) -> BTreeMap<&'static str, Vec<String>> {
        let defaults = Self::defaults(location);
        let mut used = HashSet::new();
        let mut result = BTreeMap::new();
        for position in Self::positions(location) {
            let mut ids = Vec::new();
            for id in preferences.get(position).into_iter().flatten() {
                if self.label(location, id).is_some() && used.insert(id.as_str()) {
                    ids.push(id.clone());
                }
            }
            result.insert(position, ids);
        }
        for &(position, blocks) in defaults {
            result.entry(position).or_default().extend(
                blocks
                    .iter()
                    .map(|&(id, _)| id)
                    .filter(|id| used.insert(*id))
                    .map(str::to_owned),
            );
        }
        for block in self.custom(location) {
            if used.insert(block.id.as_str())
                && let Some(ids) = result.get_mut(block.default_position.as_str())
            {
                ids.push(block.id.clone());
            }
        }
        result
    }
}

/// Storage for BookStack's `user:<id>:view-layout#<location>` JSON preferences.
///
/// ```
/// use oxshelf_core::theming::ViewBlockPreferences;
/// assert_eq!(ViewBlockPreferences::setting_key("pages-show"), "view-layout#pages-show");
/// ```
pub struct ViewBlockPreferences;

impl ViewBlockPreferences {
    /// Returns the logical per-user settings key for a layout.
    pub fn setting_key(location: &str) -> String {
        format!("view-layout#{location}")
    }

    /// Decodes a stored layout, ignoring malformed values.
    pub fn decode(
        manager: &ViewBlockManager,
        location: &str,
        value: &Value,
    ) -> BTreeMap<String, Vec<String>> {
        let decoded = value.as_str().and_then(|json| serde_json::from_str(json).ok());
        manager.validate(location, decoded.as_ref().unwrap_or(value))
    }

    /// Persists valid positions and IDs, leaving an unknown location untouched.
    pub async fn store(
        manager: &ViewBlockManager,
        settings: &SettingsRepo<'_>,
        user: u32,
        location: &str,
        value: &Value,
    ) -> sqlx::Result<()> {
        if !ViewBlockManager::defaults(location).is_empty() && (value.is_array() || value.is_object()) {
            let layout: Layout = manager.validate(location, value);
            let json =
                serde_json::to_string(&layout).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
            settings
                .set_user(user, &Self::setting_key(location), &json)
                .await?;
        }
        Ok(())
    }

    /// Clears a preference so the registered defaults apply again.
    pub async fn clear(settings: &SettingsRepo<'_>, user: u32, location: &str) -> sqlx::Result<()> {
        settings.remove_user(user, &Self::setting_key(location)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sparse_numeric_positions_are_read_in_numeric_order() {
        let location = "pages-show";
        let manager = ViewBlockManager::default();
        let sparse = json!({"left":{"10":"builtin_pages-show-tags","2":"builtin_pages-show-attachments","3":"unknown"}});
        assert_eq!(
            ViewBlockPreferences::decode(&manager, location, &json!(sparse.to_string()))["left"],
            ["builtin_pages-show-attachments", "builtin_pages-show-tags"]
        );
    }

    #[test]
    fn pinned_defaults_and_home_location_visibility() {
        assert_eq!(LOCATIONS.len(), 8);
        assert_eq!(
            ViewBlockManager::positions("home-default").collect::<Vec<_>>(),
            ["left", "center", "right", "unused"]
        );
        assert_eq!(
            ViewBlockManager::positions("pages-show").collect::<Vec<_>>(),
            ["left", "right", "unused"]
        );
        assert_eq!(
            ViewBlockManager::default().resolve("pages-show", &Layout::new())["left"],
            [
                "builtin_pages-show-tags",
                "builtin_pages-show-attachments",
                "builtin_pages-show-page-nav",
                "builtin_pages-show-book-tree",
            ]
        );
        assert_eq!(
            ViewBlockManager::get_named_locations("default").next(),
            Some(("home-default", "common.homepage"))
        );
        assert_eq!(
            ViewBlockManager::get_named_locations("page").next(),
            Some(("home-non-default", "common.homepage"))
        );
    }

    #[test]
    fn saved_moves_filter_invalid_entries_and_keep_new_defaults() {
        let location = "books-show";
        let submitted = json!({"left":["invalid", false, "builtin_books-show-actions"],
            "unused":["builtin_books-show-tags", "builtin_books-show-actions"], "center":["builtin_books-show-details"]});
        let preferences = ViewBlockPreferences::decode(
            &ViewBlockManager::default(),
            location,
            &json!(submitted.to_string()),
        );
        assert_eq!(preferences.len(), 2);
        let layout = ViewBlockManager::default().resolve(location, &preferences);
        assert_eq!(
            layout["left"],
            [
                "builtin_books-show-actions",
                "builtin_books-show-search-form",
                "builtin_books-show-shelves",
                "builtin_books-show-activity",
            ]
        );
        assert_eq!(layout["unused"], ["builtin_books-show-tags"]);
        assert_eq!(layout["right"], ["builtin_books-show-details"]);
    }
}
