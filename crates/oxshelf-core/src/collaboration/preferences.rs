use super::require_member;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    repository::Repository,
    settings::{SettingsRepo, truthy},
};
use serde_json::json;

/// The supported BookStack sort columns, in default-first order.
///
/// ```
/// use oxshelf_core::collaboration::sort_columns;
/// assert_eq!(sort_columns("tags"), ["name", "usages"]);
/// ```
pub fn sort_columns(kind: &str) -> &'static [&'static str] {
    match kind {
        "books" | "bookshelves" => &["name", "created_at", "updated_at"],
        "shelf_books" => &["default", "name", "created_at", "updated_at"],
        "tags" => &["name", "usages"],
        "users" => &["name", "email", "created_at", "updated_at", "last_activity_at"],
        "roles" => &[
            "display_name",
            "users_count",
            "permissions_count",
            "created_at",
            "updated_at",
        ],
        "webhooks" => &["name", "endpoint", "created_at", "updated_at", "active"],
        "page_revisions" => &["id"],
        _ => &[],
    }
}

/// A preference change supported by BookStack's user preference endpoints.
///
/// ```
/// use oxshelf_core::collaboration::Preference;
/// let preference = Preference::View { kind: "books", value: "grid" };
/// assert_eq!(preference.settings()?[0].0, "books_view_type");
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub enum Preference<'a> {
    /// List or grid layout.
    View {
        /// List screen name.
        kind: &'a str,
        /// Requested layout, defaulting to list.
        value: &'a str,
    },
    /// List ordering.
    Sort {
        /// List screen name.
        kind: &'a str,
        /// Supported sort column for this list.
        sort: &'a str,
        /// Direction, either `asc` or `desc`.
        order: &'a str,
    },
    /// Home details panel expansion.
    Expansion {
        /// Section name.
        kind: &'a str,
        /// Whether the section should be expanded.
        expanded: bool,
    },
    /// Inverts the current dark mode setting.
    ToggleDark,
    /// Adds or removes a code language from the favourites list.
    CodeLanguage {
        /// Editor language identifier.
        language: &'a str,
        /// Whether it should appear in the favourites list.
        active: bool,
    },
}

impl Preference<'_> {
    /// Validates and projects changes that do not depend on a stored value.
    pub fn settings(&self) -> DomainResult<Vec<(String, String)>> {
        match *self {
            Self::View {
                kind: kind @ ("books" | "bookshelves" | "bookshelf"),
                value,
            } => Ok(vec![(
                format!("{kind}_view_type"),
                if value == "grid" { "grid" } else { "list" }.into(),
            )]),
            Self::Sort { kind, sort, order }
                if sort_columns(kind).contains(&sort) && matches!(order, "asc" | "desc") =>
            {
                Ok(vec![
                    (format!("{kind}_sort"), sort.into()),
                    (format!("{kind}_sort_order"), order.into()),
                ])
            }
            Self::Expansion {
                kind: "home-details",
                expanded,
            } => Ok(vec![(
                "section_expansion#home-details".into(),
                expanded.to_string(),
            )]),
            Self::ToggleDark => Ok(vec![]),
            Self::CodeLanguage { language, .. }
                if !language.trim().is_empty()
                    && language.chars().count() <= 20
                    && !language.contains(',')
                    && !language.chars().any(char::is_control) =>
            {
                Ok(vec![])
            }
            _ => Err(DomainError::Invalid("invalid preference key or value")),
        }
    }
}

/// Validates and persists a member's preferences in their own settings namespace.
pub async fn save_preference(
    repo: &Repository,
    actor: &UserContext,
    change: Preference<'_>,
) -> DomainResult<()> {
    require_member(actor)?;
    let mut changes = change.settings()?;
    let settings = SettingsRepo::new(repo);
    let mut tx = repo.begin_domain_transaction().await?;
    match change {
        Preference::ToggleDark => {
            let key = "dark-mode-enabled";
            let current = settings.get_user_on(tx.conn(), actor.id(), key).await?;
            changes.push((key.into(), (!truthy(&current)).to_string()));
        }
        Preference::CodeLanguage { language, active } => {
            let key = "code-language-favourites";
            let current = settings.get_user_on(tx.conn(), actor.id(), key).await?;
            let mut list: Vec<_> = current
                .as_str()
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.is_empty())
                .collect();
            if active {
                if !list.contains(&language) {
                    list.push(language);
                }
            } else {
                list.retain(|value| *value != language);
            }
            changes.push((key.into(), list.join(",")));
        }
        _ => {}
    }
    for (key, value) in changes {
        settings
            .set_on(tx.conn(), &format!("user:{}:{key}", actor.id()), &json!(value))
            .await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist_and_normalization() -> DomainResult<()> {
        assert!(
            Preference::View {
                kind: "users",
                value: "grid"
            }
            .settings()
            .is_err()
        );
        assert!(
            Preference::Sort {
                kind: "bookshelf",
                sort: "name",
                order: "asc"
            }
            .settings()
            .is_err()
        );
        assert!(
            Preference::Expansion {
                kind: "bogus",
                expanded: true
            }
            .settings()
            .is_err()
        );
        assert!(
            Preference::CodeLanguage {
                language: "html,css",
                active: true
            }
            .settings()
            .is_err()
        );
        assert_eq!(
            Preference::View {
                kind: "books",
                value: "bad"
            }
            .settings()?[0]
                .1,
            "list"
        );
        for (sort, order) in [("", "asc"), ("usages", "asc"), ("name", "bad")] {
            assert!(
                Preference::Sort {
                    kind: "books",
                    sort,
                    order
                }
                .settings()
                .is_err()
            );
        }
        assert_eq!(
            Preference::Sort {
                kind: "tags",
                sort: "usages",
                order: "desc"
            }
            .settings()?,
            [
                ("tags_sort".into(), "usages".into()),
                ("tags_sort_order".into(), "desc".into())
            ],
        );
        Ok(())
    }
}
