//! Typed projections of the pinned BookStack tables.
//!
//! Secret-bearing rows intentionally do not implement `Debug` or `Serialize`.

use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use time::OffsetDateTime;

/// The four BookStack entity morph types.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntityType {
    /// A shelf, named `bookshelf` in the database.
    #[serde(rename = "bookshelf")]
    Shelf,
    /// A book.
    Book,
    /// A chapter.
    Chapter,
    /// A page.
    Page,
}

impl EntityType {
    /// Returns the BookStack discriminator for queries and routes.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shelf => "bookshelf",
            Self::Book => "book",
            Self::Chapter => "chapter",
            Self::Page => "page",
        }
    }
}

/// An unknown BookStack entity discriminator.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("unknown BookStack entity type")]
#[non_exhaustive]
pub struct UnknownEntityType;

impl TryFrom<String> for EntityType {
    type Error = UnknownEntityType;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "bookshelf" => Ok(Self::Shelf),
            "book" => Ok(Self::Book),
            "chapter" => Ok(Self::Chapter),
            "page" => Ok(Self::Page),
            _ => Err(UnknownEntityType),
        }
    }
}

/// Identifies an entity even when multiple types share a numeric ID.
///
/// ```
/// use oxshelf_core::models::{EntityKey, EntityType};
/// let book = EntityKey::new(1, EntityType::Book);
/// assert_ne!(book, EntityKey::new(1, EntityType::Page));
/// ```
#[derive(Clone, Copy, Debug, Deserialize, Eq, FromRow, Hash, PartialEq, Serialize)]
pub struct EntityKey {
    /// The ID within the given type.
    pub id: u64,
    /// The discriminator paired with the ID.
    #[serde(rename = "type")]
    #[sqlx(rename = "type", try_from = "String")]
    pub kind: EntityType,
}
crate::db::row_projection!(EntityKey {
    id,
    kind => (rename = "type", try_from = String),
});

impl EntityKey {
    /// Pairs an ID with its morph type.
    pub const fn new(id: u64, kind: EntityType) -> Self {
        Self { id, kind }
    }
}

/// The shared row in `entities`.
#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct Entity {
    /// The composite primary key.
    #[sqlx(flatten)]
    pub key: EntityKey,
    /// Display name.
    pub name: String,
    /// The URL slug.
    pub slug: String,
    /// Parent book ID, when applicable.
    pub book_id: Option<u64>,
    /// Parent chapter ID, when applicable.
    pub chapter_id: Option<u64>,
    /// Item order within its container.
    pub priority: Option<u32>,
    /// Creator user ID.
    pub created_by: Option<u32>,
    /// Most recent editor user ID.
    pub updated_by: Option<u32>,
    /// Current owner user ID.
    pub owned_by: Option<u32>,
    /// Creation time.
    pub created_at: Option<OffsetDateTime>,
    /// Last update time.
    pub updated_at: Option<OffsetDateTime>,
    /// Soft deletion time, when deleted.
    pub deleted_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Entity {
    key => (flatten),
    name,
    slug,
    book_id,
    chapter_id,
    priority,
    created_by,
    updated_by,
    owned_by,
    created_at,
    updated_at,
    deleted_at,
});

/// Container-only metadata, shared by shelves, books and chapters.
#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct ContainerData {
    /// Plain description.
    pub description: String,
    /// Rich description.
    pub description_html: String,
    /// Optional default page template ID.
    pub default_template_id: Option<u64>,
    /// Optional cover image ID.
    pub image_id: Option<u32>,
    /// Optional sorting rule ID.
    pub sort_rule_id: Option<u32>,
}
crate::db::row_projection!(ContainerData {
    description,
    description_html,
    default_template_id,
    image_id,
    sort_rule_id,
});

macro_rules! container {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Debug, FromRow, PartialEq, Eq)]
        pub struct $name {
            /// The shared entity row.
            #[sqlx(flatten)]
            pub entity: Entity,
            /// Container-specific metadata.
            #[sqlx(flatten)]
            pub data: ContainerData,
        }
        crate::db::row_projection!($name { entity => (flatten), data => (flatten) });
    };
}

container!(Shelf, "A shelf and its container metadata.");
container!(Book, "A book and its container metadata.");
container!(Chapter, "A chapter and its container metadata.");

/// A page and its storage-specific content.
#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct Page {
    /// The shared entity row.
    #[sqlx(flatten)]
    pub entity: Entity,
    /// Whether this page is an unpublished draft.
    pub draft: bool,
    /// Whether this page is a template.
    pub template: bool,
    /// Revision counter.
    pub revision_count: u32,
    /// BookStack editor identifier.
    pub editor: String,
    /// Stored HTML. Callers must apply the app's rendering rules.
    pub html: String,
    /// Plain-text content.
    pub text: String,
    /// Markdown source, when applicable.
    pub markdown: String,
}
crate::db::row_projection!(Page {
    entity => (flatten),
    draft,
    template,
    revision_count,
    editor,
    html,
    text,
    markdown,
});

/// A user record without password hashes or remember tokens.
#[derive(Clone, FromRow, PartialEq, Eq)]
pub struct User {
    /// User ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Email address.
    pub email: String,
    /// URL slug.
    pub slug: String,
    /// Case-sensitive external identity.
    pub external_auth_id: String,
    /// Built-in account marker, if any.
    pub system_name: Option<String>,
    /// Whether the email is confirmed.
    pub email_confirmed: bool,
}
crate::db::row_projection!(User {
    id,
    name,
    email,
    slug,
    external_auth_id,
    system_name,
    email_confirmed,
});

/// A user role and its security policy.
#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct Role {
    /// Role ID.
    pub id: u32,
    /// Role name as shown to users.
    pub display_name: Option<String>,
    /// Role description.
    pub description: Option<String>,
    /// Built-in role marker.
    pub system_name: String,
    /// External group mapping.
    pub external_auth_id: String,
    /// Whether role membership requires MFA.
    pub mfa_enforced: bool,
}
crate::db::row_projection!(Role {
    id,
    display_name,
    description,
    system_name,
    external_auth_id,
    mfa_enforced,
});

/// A materialized view permission for a role and entity.
#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct JointPermission {
    /// Role ID.
    pub role_id: i32,
    /// Entity morph type.
    #[sqlx(try_from = "String")]
    pub entity_type: EntityType,
    /// Entity ID within its type.
    pub entity_id: u64,
    /// Stored BookStack grant status.
    pub status: u8,
    /// User ID when the grant is owner-dependent.
    pub owner_id: Option<u32>,
}
crate::db::row_projection!(JointPermission {
    role_id,
    entity_type => (try_from = String),
    entity_id,
    status,
    owner_id,
});

/// One stored application setting.
#[derive(Clone, FromRow, PartialEq, Eq)]
pub struct Setting {
    /// The setting key.
    pub setting_key: String,
    /// Encoded setting value.
    pub value: String,
    /// BookStack value type.
    #[sqlx(rename = "type")]
    pub value_type: String,
}
crate::db::row_projection!(Setting {
    setting_key,
    value,
    value_type => (rename = "type"),
});

/// An audit activity, which can refer to non-entity objects as well as entities.
#[derive(Clone, FromRow, PartialEq, Eq)]
pub struct Activity {
    /// Activity ID.
    pub id: u32,
    /// BookStack activity name.
    #[sqlx(rename = "type")]
    pub event: String,
    /// Activity details.
    pub detail: String,
    /// Actor user ID.
    pub user_id: i32,
    /// Origin IP address.
    pub ip: String,
    /// Optional object ID.
    pub loggable_id: Option<u64>,
    /// Optional polymorphic object type.
    pub loggable_type: Option<String>,
    /// When the activity was recorded.
    pub created_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Activity {
    id,
    event => (rename = "type"),
    detail,
    user_id,
    ip,
    loggable_id,
    loggable_type,
    created_at,
});

/// An inverted-index entry keyed to the entity's type and ID.
#[derive(Clone, Debug, FromRow, PartialEq, Eq)]
pub struct SearchTerm {
    /// Search row ID.
    pub id: u32,
    /// Indexed term.
    pub term: String,
    /// Entity morph type.
    #[sqlx(try_from = "String")]
    pub entity_type: EntityType,
    /// Entity ID within its type.
    pub entity_id: u64,
    /// BookStack term weight.
    pub score: i32,
}
crate::db::row_projection!(SearchTerm {
    id,
    term,
    entity_type => (try_from = String),
    entity_id,
    score,
});

pub use crate::api_tokens::ApiToken;

/// Stored MFA enrollment value. No legacy decryption is performed in M0.
#[derive(Clone, FromRow, PartialEq, Eq)]
pub struct MfaValue {
    /// Enrollment row ID.
    pub id: u32,
    /// Enrolled user ID.
    pub user_id: i32,
    /// MFA method discriminator.
    pub method: String,
    /// Opaque encrypted value from BookStack.
    pub value: String,
}
crate::db::row_projection!(MfaValue {
    id,
    user_id,
    method,
    value,
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_keys_preserve_type() -> Result<(), serde_json::Error> {
        let shelf = EntityKey::new(42, EntityType::Shelf);
        let wire = serde_json::to_string(&shelf)?;
        assert_eq!(wire, r#"{"id":42,"type":"bookshelf"}"#);
        assert_eq!(serde_json::from_str::<EntityKey>(&wire)?, shelf);
        assert_ne!(shelf, EntityKey::new(42, EntityType::Book));
        Ok(())
    }
}
