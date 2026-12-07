//! Storage projections and partial updates for administrative API resources.

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::OxShelfConfig,
    listing::{ListingPage, ListingQuery, ListingSpec},
    models::{Activity, Entity, EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionApplicator},
    repository::Repository,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, MySql, MySqlConnection, QueryBuilder, Row, mysql::MySqlRow};
use std::collections::HashMap;
use time::OffsetDateTime;

macro_rules! fields {
    ($($name:literal),+ $(,)?) => { &[$(($name, $name)),+] };
}

const NAMES: &[(&str, &str)] = &[
    ("name", "name"),
    ("values", "`values`"),
    ("usages", "usages"),
    ("page_count", "page_count"),
    ("chapter_count", "chapter_count"),
    ("book_count", "book_count"),
    ("shelf_count", "shelf_count"),
];
const VALUES: &[(&str, &str)] = fields![
    "name",
    "value",
    "usages",
    "page_count",
    "chapter_count",
    "book_count",
    "shelf_count"
];
const ROLES: &[(&str, &str)] = fields![
    "display_name",
    "description",
    "mfa_enforced",
    "external_auth_id",
    "created_at",
    "updated_at",
    "id",
    "permissions_count",
    "users_count"
];
const USERS: &[(&str, &str)] = fields![
    "id",
    "name",
    "slug",
    "email",
    "external_auth_id",
    "created_at",
    "updated_at",
    "last_activity_at"
];
const AUDIT: &[(&str, &str)] = &[
    ("id", "id"),
    ("type", "`type`"),
    ("detail", "detail"),
    ("user_id", "user_id"),
    ("loggable_id", "loggable_id"),
    ("loggable_type", "loggable_type"),
    ("ip", "ip"),
    ("created_at", "created_at"),
];
const DELETIONS: &[(&str, &str)] = fields![
    "id",
    "deleted_by",
    "created_at",
    "updated_at",
    "deletable_type",
    "deletable_id"
];

/// A supported administrative listing.
///
/// ```
/// use oxshelf_core::api_admin::AdminListing;
/// let listing = AdminListing::TagNames;
/// ```
#[derive(Clone, Copy)]
pub enum AdminListing<'a> {
    /// Visible tag name totals.
    TagNames,
    /// Visible tag value totals for a name.
    TagValues(&'a str),
    /// Roles and their grant and membership counts.
    Roles,
    /// User accounts and their last activity time.
    Users,
    /// Audit events and their actor summaries.
    Audit,
    /// Top-level recycle-bin entries.
    Deletions,
}

impl AdminListing<'_> {
    fn spec(self) -> ListingSpec {
        let (fields, filterable_fields) = match self {
            Self::TagNames => (NAMES, Some(fields!["name"] as &[_])),
            Self::TagValues(_) => (VALUES, Some(fields!["value"] as &[_])),
            Self::Roles => (ROLES, None),
            Self::Users => (USERS, None),
            Self::Audit => (AUDIT, None),
            Self::Deletions => (DELETIONS, None),
        };
        ListingSpec {
            fields,
            filterable_fields,
        }
    }
}

/// Changes to a role, with omitted properties preserved.
///
/// ```
/// use oxshelf_core::api_admin::RolePatch;
/// let patch = RolePatch { name: Some("Operators"), ..Default::default() };
/// ```
#[derive(Default)]
pub struct RolePatch<'a> {
    /// Optional display name.
    pub name: Option<&'a str>,
    /// Optional description.
    pub description: Option<&'a str>,
    /// Optional external group.
    pub external_auth_id: Option<&'a str>,
    /// Optional MFA enforcement.
    pub mfa_enforced: Option<bool>,
    /// Optional complete replacement grants.
    pub permissions: Option<&'a [&'a str]>,
}

/// Fields accepted by the user administration API.
///
/// ```
/// use oxshelf_core::api_admin::UserPatch;
/// let patch = UserPatch { language: Some("en"), ..Default::default() };
/// ```
#[derive(Default)]
pub struct UserPatch<'a> {
    /// Optional display name.
    pub name: Option<&'a str>,
    /// Optional email address.
    pub email: Option<&'a str>,
    /// Optional replacement password.
    pub password: Option<&'a str>,
    /// Optional complete replacement role assignments.
    pub roles: Option<&'a [u32]>,
    /// Optional external identity.
    pub external_auth_id: Option<&'a str>,
    /// Optional preferred language.
    pub language: Option<&'a str>,
}

/// Partial changes to content ownership and permission overrides.
///
/// ```
/// use oxshelf_core::api_admin::ContentPermissionsPatch;
/// let patch = ContentPermissionsPatch { owner: Some(5), ..Default::default() };
/// ```
#[derive(Default)]
pub struct ContentPermissionsPatch<'a> {
    /// New owner if the user exists.
    pub owner: Option<u32>,
    /// Replacement role overrides, or none to keep them.
    pub roles: Option<&'a [EntityPermissionRule]>,
    /// Unchanged when omitted, or the new fallback (none means inherit).
    pub fallback: Option<Option<EntityPermissionRule>>,
}

impl Repository {
    /// Returns the filtered SQL page of the requested API resource.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, config: &oxshelf_core::config::OxShelfConfig) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::api_admin::AdminListing;
    /// let page = repo.admin_api_listing(actor, config, AdminListing::Users, [("count", "5")]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn admin_api_listing<'a>(
        &self,
        actor: &UserContext,
        config: &OxShelfConfig,
        listing: AdminListing<'_>,
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> DomainResult<ListingPage<Value>> {
        match listing {
            AdminListing::TagNames | AdminListing::TagValues(_) => {}
            AdminListing::Roles => actor.require(Permission::UserRolesManage)?,
            AdminListing::Users => actor.require(Permission::UsersManage)?,
            AdminListing::Audit => {
                actor.require(Permission::SettingsManage)?;
                actor.require(Permission::UsersManage)?;
            }
            AdminListing::Deletions => {
                actor.require(Permission::SettingsManage)?;
                actor.require(Permission::RestrictionsManageAll)?;
            }
        }
        let listing_query = ListingQuery::parse(config, &listing.spec(), pairs);
        let mut count = self.admin_query("COUNT(*)", actor, listing);
        listing_query.push_filters(&mut count);
        let mut rows = self.admin_query("*", actor, listing);
        listing_query.push_filters(&mut rows);
        listing_query.push_page(&mut rows);
        let mut tx = self.pool.begin().await?;
        let total: i64 = count.build_query_scalar().fetch_one(&mut *tx).await?;
        let rows = rows.build().fetch_all(&mut *tx).await?;
        let mut data = Vec::with_capacity(rows.len());
        for row in &rows {
            let item = match listing {
                AdminListing::TagNames | AdminListing::TagValues(_) => tag(row, listing)?,
                AdminListing::Users => user(row, config)?,
                AdminListing::Roles => {
                    let mut data = role(row)?;
                    data["permissions_count"] = json!(row.try_get::<i64, _>("permissions_count")?);
                    data["users_count"] = json!(row.try_get::<i64, _>("users_count")?);
                    data
                }
                AdminListing::Audit => audit(row)?,
                AdminListing::Deletions => self.deletion(row, &mut tx).await?,
            };
            data.push(item);
        }
        tx.commit().await?;
        Ok(ListingPage {
            total: total.unsigned_abs(),
            data,
        })
    }

    fn admin_query(
        &self,
        columns: &'static str,
        actor: &UserContext,
        listing: AdminListing<'_>,
    ) -> QueryBuilder<MySql> {
        let table = |name| self.prefix.table(name);
        let mut q = QueryBuilder::new(format!("SELECT {columns} FROM ("));
        match listing {
            AdminListing::Roles => {
                let (roles, members, grants) = (table("roles"), table("role_user"), table("permission_role"));
                q.push(format!(
                    "SELECT r.*,
                    (SELECT COUNT(*) FROM {members} m WHERE m.role_id=r.id) AS users_count,
                    (SELECT COUNT(*) FROM {grants} p WHERE p.role_id=r.id) AS permissions_count
                    FROM {roles} r"
                ));
            }
            AdminListing::Users => {
                q.push(self.user_projection());
            }
            AdminListing::Deletions => {
                q.push(format!("SELECT * FROM {}", table("deletions")));
            }
            AdminListing::Audit => {
                let (activities, users) = (table("activities"), table("users"));
                q.push(format!(
                    "SELECT a.*, u.id AS actor_id,u.name AS actor_name,u.slug AS actor_slug
                    FROM {activities} a LEFT JOIN {users} u ON u.id=a.user_id"
                ));
            }
            AdminListing::TagNames | AdminListing::TagValues(_) => {
                let value = match listing {
                    AdminListing::TagNames => "COUNT(DISTINCT r.value) AS `values`",
                    _ => "r.value",
                };
                q.push(format!(
                    "SELECT r.name,{value},COUNT(*) AS usages,
                     CAST(SUM(r.entity_type='page') AS UNSIGNED) AS page_count,
                     CAST(SUM(r.entity_type='chapter') AS UNSIGNED) AS chapter_count,
                     CAST(SUM(r.entity_type='book') AS UNSIGNED) AS book_count,
                     CAST(SUM(r.entity_type='bookshelf') AS UNSIGNED) AS shelf_count
                     FROM {} r WHERE 1=1",
                    table("tags")
                ));
                PermissionApplicator::new(self, actor).restrict_entity_relation_sql(&mut q);
                if let AdminListing::TagValues(name) = listing {
                    q.push(" AND r.name=")
                        .push_bind(name.to_owned())
                        .push(" GROUP BY r.name,r.value");
                } else {
                    q.push(" GROUP BY r.name");
                }
            }
        }
        q.push(") listing WHERE 1=1");
        q
    }

    fn user_projection(&self) -> String {
        let users = self.prefix.table("users");
        let activities = self.prefix.table("activities");
        let images = self.prefix.table("images");
        format!(
            "SELECT u.id,u.name,u.slug,u.email,u.external_auth_id,u.created_at,u.updated_at,
            (SELECT MAX(a.created_at) FROM {activities} a WHERE a.user_id=u.id) AS last_activity_at,
            i.path AS avatar_path
            FROM {users} u LEFT JOIN {images} i ON i.id=u.image_id AND i.type='user'"
        )
    }

    /// Returns a single role with sorted permission names and user summaries.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let role = repo.admin_api_role(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn admin_api_role(&self, actor: &UserContext, id: u32) -> DomainResult<Value> {
        actor.require(Permission::UserRolesManage)?;
        let roles = self.prefix.table("roles");
        let users = self.prefix.table("users");
        let pivot = self.prefix.table("role_user");
        let row = sqlx::query(AssertSqlSafe(format!("SELECT * FROM {roles} WHERE id=?")))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(DomainError::NotFound)?;
        let mut data = role(&row)?;
        let members: Vec<(u32, String, String)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT u.id,u.name,u.slug FROM {users} u JOIN {pivot} m ON m.user_id=u.id WHERE m.role_id=? ORDER BY u.name,u.id"
        ))).bind(id).fetch_all(&self.pool).await?;
        data["users"] = json!(
            members
                .into_iter()
                .map(|(id, name, slug)| json!({"id":id,"name":name,"slug":slug}))
                .collect::<Vec<_>>()
        );
        data["permissions"] = json!(self.role_grants(actor, id).await?);
        Ok(data)
    }

    /// Returns a single user projection, including role labels and without credentials.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, config: &oxshelf_core::config::OxShelfConfig) -> oxshelf_core::DomainResult<()> {
    /// let user = repo.admin_api_user(actor, config, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn admin_api_user(
        &self,
        actor: &UserContext,
        config: &OxShelfConfig,
        id: u32,
    ) -> DomainResult<Value> {
        actor.require(Permission::UsersManage)?;
        let row = sqlx::query(AssertSqlSafe(format!("{} WHERE u.id=?", self.user_projection())))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(DomainError::NotFound)?;
        let mut data = user(&row, config)?;
        let roles = self.prefix.table("roles");
        let pivot = self.prefix.table("role_user");
        let assignments: Vec<(u32, Option<String>)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT r.id,r.display_name FROM {roles} r JOIN {pivot} m ON m.role_id=r.id WHERE m.user_id=? ORDER BY r.id"
        ))).bind(id).fetch_all(&self.pool).await?;
        data["roles"] = json!(
            assignments
                .into_iter()
                .map(|(id, name)| json!({"id":id,"display_name":name}))
                .collect::<Vec<_>>()
        );
        Ok(data)
    }

    async fn deletion(&self, row: &MySqlRow, db: &mut MySqlConnection) -> DomainResult<Value> {
        let entities = self.prefix.table("entities");
        let id: u64 = row.try_get("deletable_id")?;
        let kind: String = row.try_get("deletable_type")?;
        let entity = self.deleted_entity_projection(db, id, &kind).await?;
        let mut summary = Value::Null;
        if let Some((entity, resource)) = entity {
            summary = resource;
            if let Some(book) = entity.book_id {
                let (id, kind) = entity
                    .chapter_id
                    .filter(|id| *id != 0)
                    .map_or((book, "book"), |id| (id, "chapter"));
                summary["parent"] = self.deleted_entity_projection(db, id, kind).await?.map_or(
                    Value::Null,
                    |(_, mut parent)| {
                        parent["type"] = json!(kind);
                        parent
                    },
                );
            }
            if matches!(entity.key.kind, EntityType::Book | EntityType::Chapter) {
                let parent = if entity.key.kind == EntityType::Book {
                    "book_id"
                } else {
                    "chapter_id"
                };
                let counts: Vec<(String, i64)> = sqlx::query_as(AssertSqlSafe(format!(
                    "SELECT type,COUNT(*) FROM {entities} WHERE {parent}=? AND type IN ('page','chapter') GROUP BY type"
                ))).bind(id).fetch_all(&mut *db).await?;
                let count = |kind| counts.iter().find(|(t, _)| t == kind).map_or(0, |(_, n)| *n);
                summary["pages_count"] = json!(count("page"));
                if entity.key.kind == EntityType::Book {
                    summary["chapters_count"] = json!(count("chapter"));
                }
            }
        }
        Ok(json!({
            "id":row.try_get::<u32,_>("id")?, "deleted_by":row.try_get::<Option<u32>,_>("deleted_by")?,
            "deletable_id":id, "deletable_type":kind, "deletable":summary,
            "created_at":date(row.try_get("created_at")?), "updated_at":date(row.try_get("updated_at")?),
        }))
    }

    async fn deleted_entity_projection(
        &self,
        db: &mut MySqlConnection,
        id: u64,
        kind: &str,
    ) -> DomainResult<Option<(Entity, Value)>> {
        let entities = self.prefix.table("entities");
        let containers = self.prefix.table("entity_container_data");
        let pages = self.prefix.table("entity_page_data");
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT e.*,c.description,c.default_template_id,c.image_id,c.sort_rule_id,
                p.draft,p.template,p.revision_count,p.editor,b.slug AS book_slug
             FROM {entities} e
             LEFT JOIN {containers} c ON c.entity_id=e.id AND c.entity_type=e.type
             LEFT JOIN {pages} p ON p.page_id=e.id AND e.type='page'
             LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book'
             WHERE e.id=? AND e.type=?"
        )))
        .bind(id)
        .bind(kind)
        .fetch_optional(db)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let entity = <Entity as sqlx::FromRow<_>>::from_row(&row)?;
        let mut summary = json!({
            "id":entity.key.id,"name":entity.name,"slug":entity.slug,
            "created_by":entity.created_by,"updated_by":entity.updated_by,"owned_by":entity.owned_by,
            "created_at":date(entity.created_at),"updated_at":date(entity.updated_at),
        });
        if let Some(book_id) = entity.book_id {
            summary["book_id"] = json!(book_id);
            summary["priority"] = json!(entity.priority);
            summary["book_slug"] = json!(row.try_get::<Option<String>, _>("book_slug")?);
        }
        match entity.key.kind {
            EntityType::Page => {
                summary["chapter_id"] = json!(entity.chapter_id);
                summary["draft"] = json!(row.try_get::<Option<bool>, _>("draft")?);
                summary["template"] = json!(row.try_get::<Option<bool>, _>("template")?);
                summary["revision_count"] = json!(row.try_get::<Option<u32>, _>("revision_count")?);
                summary["editor"] = json!(row.try_get::<Option<String>, _>("editor")?);
            }
            EntityType::Shelf | EntityType::Book | EntityType::Chapter => {
                summary["description"] = json!(row.try_get::<Option<String>, _>("description")?);
                if entity.key.kind != EntityType::Shelf {
                    summary["default_template_id"] =
                        json!(row.try_get::<Option<u64>, _>("default_template_id")?);
                }
                if entity.key.kind == EntityType::Book {
                    summary["image_id"] = json!(row.try_get::<Option<u32>, _>("image_id")?);
                    summary["sort_rule_id"] = json!(row.try_get::<Option<u32>, _>("sort_rule_id")?);
                }
            }
        }
        Ok(Some((entity, summary)))
    }

    pub(crate) async fn content_permission_resource(
        &self,
        db: &mut MySqlConnection,
        entity: &Entity,
    ) -> DomainResult<Value> {
        let users = self.prefix.table("users");
        let perms = self.prefix.table("entity_permissions");
        let roles = self.prefix.table("roles");
        let owner: Option<(u32, String, String)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id,name,slug FROM {users} WHERE id=?"
        )))
        .bind(entity.owned_by)
        .fetch_optional(&mut *db)
        .await?;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT p.role_id,p.`view`,p.`create`,p.`update`,p.`delete`,r.display_name,r.id AS existing_role
             FROM {perms} p LEFT JOIN {roles} r ON r.id=p.role_id
             WHERE p.entity_id=? AND p.entity_type=? ORDER BY p.role_id"
        )))
        .bind(entity.key.id)
        .bind(entity.key.kind.as_str())
        .fetch_all(db)
        .await?;
        let mut fallback = json!({"inheriting":true,"view":null,"create":null,"update":null,"delete":null});
        let mut rules = Vec::new();
        for row in rows {
            let rule = <EntityPermissionRule as sqlx::FromRow<_>>::from_row(&row)?;
            let mut props =
                json!({"view":rule.view,"create":rule.create,"update":rule.update,"delete":rule.delete});
            if rule.role_id == 0 {
                props["inheriting"] = json!(false);
                fallback = props;
            } else {
                props["role_id"] = json!(rule.role_id);
                if let Some(role) = row.try_get::<Option<u32>, _>("existing_role")? {
                    props["role"] =
                        json!({"id":role,"display_name":row.try_get::<Option<String>,_>("display_name")?});
                } else {
                    props["role"] = Value::Null;
                }
                rules.push(props);
            }
        }
        Ok(json!({
            "owner":owner.map(|(id,name,slug)| json!({"id":id,"name":name,"slug":slug})),
            "role_permissions":rules,"fallback_permissions":fallback,
        }))
    }

    /// Reads published page flags, visible parent chapter metadata and tags in one batch.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let details = repo.admin_api_search_details(actor, &[key]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn admin_api_search_details(
        &self,
        actor: &UserContext,
        keys: &[EntityKey],
    ) -> DomainResult<HashMap<EntityKey, Value>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let entities = self.prefix.table("entities");
        let pages = self.prefix.table("entity_page_data");
        let tags = self.prefix.table("tags");
        let access = PermissionApplicator::new(self, actor);
        let mut query = QueryBuilder::new(format!(
            "SELECT e.id,e.type,p.draft,p.template,t.name,t.value,t.`order` AS tag_order,
                chapter.id AS visible_chapter_id,chapter.name AS chapter_name,chapter.slug AS chapter_slug
             FROM {entities} e LEFT JOIN {pages} p ON e.type='page' AND p.page_id=e.id
             LEFT JOIN {tags} t ON t.entity_id=e.id AND t.entity_type=e.type
             LEFT JOIN (SELECT e.id,e.name,e.slug,e.book_id FROM {entities} e
                        WHERE e.type='chapter' AND e.deleted_at IS NULL"
        ));
        access.restrict_entity_sql(&mut query);
        query.push(
            ") chapter ON chapter.id=e.chapter_id AND chapter.book_id=e.book_id
            WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)",
        );
        access.restrict_entity_sql(&mut query);
        query.push(" AND (e.id,e.type) IN (");
        let mut pairs = query.separated(",");
        for key in keys {
            pairs
                .push("(")
                .push_bind_unseparated(key.id)
                .push_unseparated(",")
                .push_bind_unseparated(key.kind.as_str())
                .push_unseparated(")");
        }
        query.push(") ORDER BY t.`order`,t.id");
        let rows = query.build().fetch_all(&self.pool).await?;
        let mut output = HashMap::new();
        for row in rows {
            let key = <EntityKey as sqlx::FromRow<_>>::from_row(&row)?;
            let item = match output.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let mut data = json!({"tags":[]});
                    if key.kind == EntityType::Page {
                        data["draft"] = json!(row.try_get::<bool, _>("draft")?);
                        data["template"] = json!(row.try_get::<bool, _>("template")?);
                        if let Some(chapter) = row.try_get::<Option<u64>, _>("visible_chapter_id")? {
                            data["chapter"] = json!({
                                "id":chapter,"name":row.try_get::<String,_>("chapter_name")?,
                                "slug":row.try_get::<String,_>("chapter_slug")?,
                            });
                        }
                    }
                    entry.insert(data)
                }
            };
            if let Some(name) = row.try_get::<Option<String>, _>("name")?
                && let Some(tags) = item["tags"].as_array_mut()
            {
                tags.push(json!({"name":name,"value":row.try_get::<String,_>("value")?,"order":row.try_get::<i32,_>("tag_order")?}));
            }
        }
        Ok(output)
    }
}

fn date(timestamp: Option<OffsetDateTime>) -> Option<String> {
    let t = timestamp?.to_offset(time::UtcOffset::UTC);
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.microsecond()
    ))
}

fn tag(row: &MySqlRow, listing: AdminListing<'_>) -> sqlx::Result<Value> {
    let mut tag = json!({
        "name":row.try_get::<String,_>("name")?, "usages":row.try_get::<i64,_>("usages")?,
        "page_count":row.try_get::<u64,_>("page_count")?, "chapter_count":row.try_get::<u64,_>("chapter_count")?,
        "book_count":row.try_get::<u64,_>("book_count")?, "shelf_count":row.try_get::<u64,_>("shelf_count")?,
    });
    match listing {
        AdminListing::TagValues(_) => tag["value"] = json!(row.try_get::<String, _>("value")?),
        _ => tag["values"] = json!(row.try_get::<i64, _>("values")?),
    }
    Ok(tag)
}

fn user(row: &MySqlRow, config: &OxShelfConfig) -> sqlx::Result<Value> {
    let id: u32 = row.try_get("id")?;
    let slug: String = row.try_get("slug")?;
    let avatar_path: Option<String> = row.try_get("avatar_path")?;
    let url = |segments: &[&str]| config.url(segments).ok().map(|url| url.to_string());
    let avatar = avatar_path
        .as_deref()
        .and_then(|path| {
            let path = path.trim_start_matches('/');
            let (directory, filename) = path.rsplit_once('/')?;
            if !directory.starts_with("uploads/images/") || filename.is_empty() {
                return None;
            }
            let mut segments: Vec<_> = directory.split('/').collect();
            segments.extend(["thumbs-50-50", filename]);
            url(&segments)
        })
        .or_else(|| url(&["user_avatar.png"]));
    Ok(json!({
        "id":id,"name":row.try_get::<String,_>("name")?,"slug":slug,
        "email":row.try_get::<String,_>("email")?,"external_auth_id":row.try_get::<String,_>("external_auth_id")?,
        "created_at":date(row.try_get("created_at")?), "updated_at":date(row.try_get("updated_at")?),
        "last_activity_at":date(row.try_get("last_activity_at")?),
        "profile_url":url(&["user",&slug]),"edit_url":url(&["settings","users",&id.to_string()]),"avatar_url":avatar,
    }))
}

fn role(row: &MySqlRow) -> sqlx::Result<Value> {
    Ok(json!({
        "id":row.try_get::<u32,_>("id")?,"display_name":row.try_get::<Option<String>,_>("display_name")?,
        "description":row.try_get::<Option<String>,_>("description")?,
        "system_name":row.try_get::<String,_>("system_name")?,"mfa_enforced":row.try_get::<bool,_>("mfa_enforced")?,
        "external_auth_id":row.try_get::<String,_>("external_auth_id")?,
        "created_at":date(row.try_get("created_at")?), "updated_at":date(row.try_get("updated_at")?),
    }))
}

fn audit(row: &MySqlRow) -> sqlx::Result<Value> {
    let activity = <Activity as sqlx::FromRow<_>>::from_row(row)?;
    let user = match row.try_get::<Option<u32>, _>("actor_id")? {
        Some(id) => {
            json!({"id":id,"name":row.try_get::<String,_>("actor_name")?,"slug":row.try_get::<String,_>("actor_slug")?})
        }
        None => Value::Null,
    };
    Ok(json!({
        "id":activity.id,"type":activity.event,"detail":activity.detail,"user_id":activity.user_id,
        "loggable_id":activity.loggable_id,"loggable_type":activity.loggable_type,
        "ip":activity.ip,"created_at":date(activity.created_at),"user":user,
    }))
}
