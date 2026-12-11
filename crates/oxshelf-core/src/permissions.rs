//! BookStack entity overrides and indexed visibility checks.

use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    hooks::EntityEvent,
    models::{Entity, EntityKey, EntityType},
    repository::Repository,
};
use sqlx::AssertSqlSafe;
use std::collections::{HashMap, HashSet};

macro_rules! permission_names {
    ($($name:ident => $value:literal),+ $(,)?) => {
        /// Role permission names and entity action aliases.
        ///
        /// ```
        /// use oxshelf_core::permissions::Permission;
        /// assert_eq!(Permission::RevisionViewAll.as_str(), "revision-view-all");
        /// ```
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum Permission {
            $(#[doc = concat!("The `", $value, "` permission.")] $name,)+
        }
        impl std::str::FromStr for Permission {
            type Err = DomainError;

            fn from_str(name: &str) -> DomainResult<Self> {
                match name {
                    $($value => Ok(Self::$name),)+
                    _ => Err(DomainError::Invalid("unknown permission")),
                }
            }
        }
        impl Permission {
            /// Returns the BookStack permission name.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$name => $value,)+ }
            }
        }
    };
}

permission_names! {
    View => "view",
    Create => "create",
    Update => "update",
    Delete => "delete",
    SettingsManage => "settings-manage",
    UsersManage => "users-manage",
    UserRolesManage => "user-roles-manage",
    RestrictionsManageAll => "restrictions-manage-all",
    RestrictionsManageOwn => "restrictions-manage-own",
    BookCreateAll => "book-create-all",
    BookCreateOwn => "book-create-own",
    BookUpdateAll => "book-update-all",
    BookUpdateOwn => "book-update-own",
    BookDeleteAll => "book-delete-all",
    BookDeleteOwn => "book-delete-own",
    PageCreateAll => "page-create-all",
    PageCreateOwn => "page-create-own",
    PageUpdateAll => "page-update-all",
    PageUpdateOwn => "page-update-own",
    PageDeleteAll => "page-delete-all",
    PageDeleteOwn => "page-delete-own",
    ChapterCreateAll => "chapter-create-all",
    ChapterCreateOwn => "chapter-create-own",
    ChapterUpdateAll => "chapter-update-all",
    ChapterUpdateOwn => "chapter-update-own",
    ChapterDeleteAll => "chapter-delete-all",
    ChapterDeleteOwn => "chapter-delete-own",
    ImageCreateAll => "image-create-all",
    ImageCreateOwn => "image-create-own",
    ImageUpdateAll => "image-update-all",
    ImageUpdateOwn => "image-update-own",
    ImageDeleteAll => "image-delete-all",
    ImageDeleteOwn => "image-delete-own",
    BookViewAll => "book-view-all",
    BookViewOwn => "book-view-own",
    PageViewAll => "page-view-all",
    PageViewOwn => "page-view-own",
    ChapterViewAll => "chapter-view-all",
    ChapterViewOwn => "chapter-view-own",
    AttachmentCreateAll => "attachment-create-all",
    AttachmentCreateOwn => "attachment-create-own",
    AttachmentUpdateAll => "attachment-update-all",
    AttachmentUpdateOwn => "attachment-update-own",
    AttachmentDeleteAll => "attachment-delete-all",
    AttachmentDeleteOwn => "attachment-delete-own",
    CommentCreateAll => "comment-create-all",
    CommentCreateOwn => "comment-create-own",
    CommentUpdateAll => "comment-update-all",
    CommentUpdateOwn => "comment-update-own",
    CommentDeleteAll => "comment-delete-all",
    CommentDeleteOwn => "comment-delete-own",
    BookshelfViewAll => "bookshelf-view-all",
    BookshelfViewOwn => "bookshelf-view-own",
    BookshelfCreateAll => "bookshelf-create-all",
    BookshelfCreateOwn => "bookshelf-create-own",
    BookshelfUpdateAll => "bookshelf-update-all",
    BookshelfUpdateOwn => "bookshelf-update-own",
    BookshelfDeleteAll => "bookshelf-delete-all",
    BookshelfDeleteOwn => "bookshelf-delete-own",
    TemplatesManage => "templates-manage",
    AccessApi => "access-api",
    AccessMcp => "access-mcp",
    ContentExport => "content-export",
    EditorChange => "editor-change",
    ReceiveNotifications => "receive-notifications",
    ContentImport => "content-import",
    RevisionViewAll => "revision-view-all",
    RestrictionsManage => "restrictions-manage",
    AttachmentCreate => "attachment-create",
    AttachmentDelete => "attachment-delete",
    AttachmentUpdate => "attachment-update",
    CommentDelete => "comment-delete",
    CommentUpdate => "comment-update",
    ImageDelete => "image-delete",
    ImageUpdate => "image-update",
    BookCreate => "book-create",
    BookDelete => "book-delete",
    BookUpdate => "book-update",
    BookView => "book-view",
    BookshelfCreate => "bookshelf-create",
    BookshelfDelete => "bookshelf-delete",
    BookshelfUpdate => "bookshelf-update",
    BookshelfView => "bookshelf-view",
    ChapterCreate => "chapter-create",
    ChapterDelete => "chapter-delete",
    ChapterUpdate => "chapter-update",
    ChapterView => "chapter-view",
    PageCreate => "page-create",
    PageDelete => "page-delete",
    PageUpdate => "page-update",
    PageView => "page-view",
}

impl Permission {
    fn column(self) -> DomainResult<&'static str> {
        match self {
            Self::View => Ok("\"view\""),
            Self::Create => Ok("\"create\""),
            Self::Update => Ok("\"update\""),
            Self::Delete => Ok("\"delete\""),
            _ => Err(DomainError::Invalid("expected a generic entity action")),
        }
    }
}

/// BookStack's ordered joint-permission states.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum PermissionStatus {
    /// No implicit grant.
    ImplicitDeny = 0,
    /// Implicit grant.
    ImplicitAllow = 1,
    /// Role-specific denial.
    ExplicitDeny = 2,
    /// Role-specific grant.
    ExplicitAllow = 3,
}

impl PermissionStatus {
    /// Whether this state grants access independent of ownership.
    pub const fn allows(self) -> bool {
        matches!(self, Self::ImplicitAllow | Self::ExplicitAllow)
    }
}

/// The four actions overridden for one role, or for all roles when role ID is zero.
///
/// ```
/// use oxshelf_core::permissions::EntityPermissionRule;
/// let fallback = EntityPermissionRule { view: true, ..Default::default() };
/// assert_eq!(fallback.role_id, 0);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct EntityPermissionRule {
    /// Role ID, or zero for fallback.
    pub role_id: u32,
    /// Read content.
    pub view: bool,
    /// Create content.
    pub create: bool,
    /// Edit content.
    pub update: bool,
    /// Delete content.
    pub delete: bool,
}
crate::db::row_projection!(EntityPermissionRule {
    role_id,
    view,
    create,
    update,
    delete,
});

impl EntityPermissionRule {
    fn allows(self, action: Permission) -> bool {
        match action {
            Permission::View => self.view,
            Permission::Create => self.create,
            Permission::Update => self.update,
            Permission::Delete => self.delete,
            _ => false,
        }
    }
}

/// An override attached to a composite entity key.
#[derive(Clone, Copy, Debug, sqlx::FromRow)]
pub struct EntityPermission {
    /// Entity ID within its type.
    pub entity_id: u64,
    /// Entity morph type.
    #[sqlx(try_from = "String")]
    pub entity_type: EntityType,
    /// Per-role or fallback access.
    #[sqlx(flatten)]
    pub rule: EntityPermissionRule,
}
crate::db::row_projection!(EntityPermission {
    entity_id,
    entity_type => (try_from = String),
    rule => (flatten),
});

fn chain(entity: &Entity) -> impl Iterator<Item = EntityKey> {
    let chapter = (entity.key.kind == EntityType::Page)
        .then_some(entity.chapter_id)
        .flatten()
        .filter(|id| *id != 0)
        .map(|id| EntityKey::new(id, EntityType::Chapter));
    let book = matches!(entity.key.kind, EntityType::Page | EntityType::Chapter)
        .then_some(entity.book_id)
        .flatten()
        .map(|id| EntityKey::new(id, EntityType::Book));
    [Some(entity.key), chapter, book].into_iter().flatten()
}

/// Evaluates the nearest entity overrides for a user's roles.
pub struct EntityPermissionEvaluator;

impl EntityPermissionEvaluator {
    /// Returns the entity override or `None` to defer to role content grants.
    pub fn evaluate(
        entity: &Entity,
        rules: &[EntityPermission],
        roles: &[u32],
        admin: bool,
        action: Permission,
    ) -> DomainResult<Option<PermissionStatus>> {
        MassEntityPermissionEvaluator::new(rules).evaluate(entity, roles, admin, action)
    }
}

/// Indexes entity rules once for repeated evaluation.
pub struct MassEntityPermissionEvaluator {
    rules: HashMap<EntityKey, HashMap<u32, EntityPermissionRule>>,
}

impl MassEntityPermissionEvaluator {
    /// Indexes rules in order, preserving the first rule for duplicate legacy rows.
    pub fn new(permissions: &[EntityPermission]) -> Self {
        let mut rules = HashMap::<_, HashMap<_, _>>::new();
        for row in permissions {
            rules
                .entry(EntityKey::new(row.entity_id, row.entity_type))
                .or_default()
                .entry(row.rule.role_id)
                .or_insert(row.rule);
        }
        Self { rules }
    }

    /// Evaluates a single entity for one or more roles.
    pub fn evaluate(
        &self,
        entity: &Entity,
        roles: &[u32],
        admin: bool,
        action: Permission,
    ) -> DomainResult<Option<PermissionStatus>> {
        action.column()?;
        if admin {
            return Ok(Some(PermissionStatus::ExplicitAllow));
        }
        if roles.is_empty() {
            return Ok(Some(PermissionStatus::ImplicitDeny));
        }
        let mut seen = HashSet::new();
        let mut status = None;
        for key in chain(entity) {
            let Some(rules) = self.rules.get(&key) else {
                continue;
            };
            for role in roles.iter().filter(|role| **role != 0) {
                if let Some(rule) = rules.get(role)
                    && seen.insert(*role)
                {
                    if rule.allows(action) {
                        return Ok(Some(PermissionStatus::ExplicitAllow));
                    }
                    status = Some(PermissionStatus::ExplicitDeny);
                }
            }
            if let Some(rule) = rules.get(&0) {
                return Ok(status.or(Some(if rule.allows(action) {
                    PermissionStatus::ImplicitAllow
                } else {
                    PermissionStatus::ImplicitDeny
                })));
            }
        }
        Ok(status)
    }
}

/// Maintains materialized view grants for one namespace.
pub struct JointPermissionBuilder<'a>(pub(crate) &'a Repository);

impl<'a> JointPermissionBuilder<'a> {
    /// Creates a builder for a repository.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Rebuilds the entire view index transactionally.
    pub async fn rebuild_for_all(&self) -> DomainResult<()> {
        let mut tx = self.0.begin_domain().await?;
        self.rebuild(&mut tx, None, None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Rebuilds grants for an entity and its related hierarchy, including trashed children.
    pub async fn rebuild_for_entity(&self, key: EntityKey) -> DomainResult<()> {
        let mut tx = self.0.begin_domain().await?;
        self.rebuild(&mut tx, Some(key), None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Rebuilds the view index for one role.
    pub async fn rebuild_for_role(&self, role_id: u32) -> DomainResult<()> {
        let mut tx = self.0.begin_domain().await?;
        self.rebuild(&mut tx, None, Some(role_id)).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn rebuild(
        &self,
        db: &mut DbConn,
        key: Option<EntityKey>,
        role: Option<u32>,
    ) -> DomainResult<()> {
        let prefix = &self.0.prefix;
        let entities = prefix.quoted_table(db.kind(), "entities");
        let joint = prefix.quoted_table(db.kind(), "joint_permissions");
        let roles = prefix.quoted_table(db.kind(), "roles");
        let pivot = prefix.quoted_table(db.kind(), "permission_role");
        let permissions = prefix.quoted_table(db.kind(), "role_permissions");
        let mut select = QueryBuilder::new(format!(
            "SELECT r.id, r.system_name, p.name FROM {roles} r LEFT JOIN {pivot} rp ON r.id=rp.role_id LEFT JOIN {permissions} p ON p.id=rp.permission_id"
        ));
        if let Some(role) = role {
            select.push(" WHERE r.id=").push_bind(role);
        }
        let records = select
            .build_query_as::<(u32, String, Option<String>)>()
            .fetch_all(&mut *db)
            .await?;
        let mut grants = HashMap::<u32, (bool, HashSet<String>)>::new();
        for (role, system_name, permission) in records {
            let r = grants
                .entry(role)
                .or_insert_with(|| (system_name == "admin", HashSet::new()));
            if let Some(name) = permission {
                r.1.insert(name);
            }
        }

        if key.is_none() {
            let mut del = QueryBuilder::new(format!("DELETE FROM {joint}"));
            if let Some(role) = role {
                del.push(" WHERE role_id=").push_bind(role);
            }
            del.build().execute(&mut *db).await?;
        }

        let target = match key {
            Some(key) => Some(
                crate::db::query_as::<Entity>(AssertSqlSafe(format!(
                    "SELECT * FROM {entities} WHERE id=? AND type=?"
                )))
                .bind(key.id)
                .bind(key.kind.as_str())
                .fetch_optional(&mut *db)
                .await?
                .ok_or(DomainError::NotFound)?,
            ),
            None => None,
        };
        let mut cursor = None::<(u64, EntityType)>;
        loop {
            let mut query = QueryBuilder::new(format!("SELECT * FROM {entities} WHERE TRUE"));
            if let Some(target) = &target {
                let key = target.key;
                query
                    .push(" AND ((id=")
                    .push_bind(key.id)
                    .push(" AND type=")
                    .push_bind(key.kind.as_str())
                    .push(")");
                match key.kind {
                    EntityType::Book => {
                        query
                            .push(" OR (book_id=")
                            .push_bind(key.id)
                            .push(" AND type IN (")
                            .push_bind("chapter")
                            .push(",")
                            .push_bind("page")
                            .push("))");
                    }
                    EntityType::Chapter => {
                        query
                            .push(" OR (chapter_id=")
                            .push_bind(key.id)
                            .push(" AND type=")
                            .push_bind("page")
                            .push(")");
                    }
                    _ => {}
                }
                // Rebuild ancestors too, as the oracle does for individual book children.
                for ancestor in chain(target).skip(1) {
                    query
                        .push(" OR (id=")
                        .push_bind(ancestor.id)
                        .push(" AND type=")
                        .push_bind(ancestor.kind.as_str())
                        .push(")");
                }
                query.push(")");
            } else if role.is_some() {
                query
                    .push(" AND (type<>")
                    .push_bind("bookshelf")
                    .push(" OR deleted_at IS NULL)");
            }
            if let Some((id, kind)) = cursor {
                query
                    .push(" AND (id > ")
                    .push_bind(id)
                    .push(" OR (id = ")
                    .push_bind(id)
                    .push(" AND type > ")
                    .push_bind(kind.as_str())
                    .push("))");
            }
            query.push(" ORDER BY id, type LIMIT ").push_bind(250u32);
            let batch = query.build_query_as::<Entity>().fetch_all(&mut *db).await?;
            let Some(last) = batch.last() else { break };
            cursor = Some((last.key.id, last.key.kind));
            if key.is_some() {
                let mut del = QueryBuilder::new(format!("DELETE FROM {joint} WHERE "));
                if let Some(role) = role {
                    del.push("role_id=").push_bind(role).push(" AND ");
                }
                del.push("(entity_id, entity_type) IN (");
                let mut keys = del.separated(",");
                for entity in &batch {
                    keys.push("(")
                        .push_bind_unseparated(entity.key.id)
                        .push_unseparated(",")
                        .push_bind_unseparated(entity.key.kind.as_str())
                        .push_unseparated(")");
                }
                del.push(")").build().execute(&mut *db).await?;
            }
            let keys = batch.iter().flat_map(chain).collect::<HashSet<_>>();
            let rules = self.load_rules(db, &keys.into_iter().collect::<Vec<_>>()).await?;
            let eval = MassEntityPermissionEvaluator::new(&rules);
            let mut rows = Vec::new();
            for entity in &batch {
                let all = format!("{}-view-all", entity.key.kind.as_str());
                let own = format!("{}-view-own", entity.key.kind.as_str());
                for (&role, (admin, permissions)) in &grants {
                    let explicit = eval.evaluate(entity, &[role], *admin, Permission::View)?;
                    let (status, owned) = if *admin {
                        (PermissionStatus::ExplicitAllow, true)
                    } else if let Some(status) = explicit {
                        (status, false)
                    } else {
                        (
                            if permissions.contains(&all) {
                                PermissionStatus::ImplicitAllow
                            } else {
                                PermissionStatus::ImplicitDeny
                            },
                            permissions.contains(&own),
                        )
                    };
                    let role = i32::try_from(role)
                        .map_err(|_| DomainError::Invalid("role ID exceeds joint index range"))?;
                    rows.push((
                        role,
                        entity.key,
                        status,
                        entity.owned_by.filter(|id| owned && *id != 0),
                    ));
                }
            }
            for chunk in rows.chunks(500) {
                let mut insert = QueryBuilder::new(format!(
                    "INSERT INTO {joint} (role_id, entity_type, entity_id, status, owner_id) "
                ));
                insert.push_values(chunk, |mut row, (role, key, status, owner)| {
                    row.push_bind(*role)
                        .push_bind(key.kind.as_str())
                        .push_bind(key.id)
                        .push_bind(*status as u8)
                        .push_bind(*owner);
                });
                insert.push(if db.kind().mysql_family() {
                    " ON DUPLICATE KEY UPDATE status=VALUES(status), owner_id=VALUES(owner_id)"
                } else {
                    " ON CONFLICT (role_id,entity_type,entity_id) DO UPDATE SET status=excluded.status,owner_id=excluded.owner_id"
                });
                insert.build().execute(&mut *db).await?;
            }
        }
        Ok(())
    }

    async fn load_rules(&self, db: &mut DbConn, keys: &[EntityKey]) -> sqlx::Result<Vec<EntityPermission>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let table = self.0.table("entity_permissions");
        let mut select = QueryBuilder::new(format!(
            "SELECT * FROM {table} WHERE (entity_id, entity_type) IN ("
        ));
        for (i, key) in keys.iter().enumerate() {
            if i != 0 {
                select.push(",");
            }
            select
                .push("(")
                .push_bind(key.id)
                .push(",")
                .push_bind(key.kind.as_str())
                .push(")");
        }
        select.push(") ORDER BY id");
        select.build_query_as().fetch_all(&mut *db).await
    }
}

enum OwnableCheck {
    Resolved(bool),
    NeedsRules { action: Permission, fallback: bool },
}

/// Applies BookStack's direct and query-level visibility rules for a user.
pub struct PermissionApplicator<'a> {
    repo: &'a Repository,
    user: &'a UserContext,
}

impl<'a> PermissionApplicator<'a> {
    /// Associates queries with an authenticated or guest user context.
    pub fn new(repo: &'a Repository, user: &'a UserContext) -> Self {
        Self { repo, user }
    }

    /// Checks an entity action. Pass the parent and a typed create alias (e.g. `PageCreate`) for creation.
    pub async fn check_ownable_user_access(
        &self,
        entity: &Entity,
        permission: Permission,
    ) -> DomainResult<bool> {
        let mut db = self.repo.pool.acquire().await?;
        self.check_on(&mut db, entity, permission).await
    }

    pub(crate) async fn check_on(
        &self,
        db: &mut DbConn,
        entity: &Entity,
        permission: Permission,
    ) -> DomainResult<bool> {
        if self.user.role_ids().is_empty() {
            return Ok(false);
        }
        if permission == Permission::View
            && entity.key.kind == EntityType::Page
            && !self.repo.draft_visible_to(db, self.user, entity).await?
        {
            return Ok(false);
        }
        match self.classify_ownable_permission(entity, permission)? {
            OwnableCheck::Resolved(allowed) => Ok(allowed),
            OwnableCheck::NeedsRules { action, fallback } => {
                let rules = JointPermissionBuilder(self.repo)
                    .load_rules(db, &chain(entity).collect::<Vec<_>>())
                    .await?;
                let status =
                    EntityPermissionEvaluator::evaluate(entity, &rules, self.user.role_ids(), false, action)?;
                Ok(status.map_or(fallback, PermissionStatus::allows))
            }
        }
    }

    /// Evaluates `permissions` across all supplied `entities` using batched rule reads and the
    /// same `EntityPermissionEvaluator` as [`Self::check_ownable_user_access`].
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, entities: &[oxshelf_core::models::Entity]) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::permissions::{Permission, PermissionApplicator};
    /// let results = PermissionApplicator::new(repo, actor)
    ///     .check_ownable_user_access_batch(entities, &[Permission::BookUpdate, Permission::BookDelete])
    ///     .await?;
    /// # let _ = results;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn check_ownable_user_access_batch(
        &self,
        entities: &[Entity],
        permissions: &[Permission],
    ) -> DomainResult<HashMap<EntityKey, Vec<bool>>> {
        let mut out: HashMap<EntityKey, Vec<bool>> = HashMap::with_capacity(entities.len());
        if entities.is_empty() || permissions.is_empty() {
            for entity in entities {
                out.insert(entity.key, Vec::new());
            }
            return Ok(out);
        }
        if self.user.role_ids().is_empty() {
            for entity in entities {
                out.insert(entity.key, vec![false; permissions.len()]);
            }
            return Ok(out);
        }

        let mut need_rules = false;
        let mut need_draft_view = false;
        for entity in entities {
            for &permission in permissions {
                if permission == Permission::View && entity.key.kind == EntityType::Page {
                    need_draft_view = true;
                }
                if matches!(
                    self.classify_ownable_permission(entity, permission)?,
                    OwnableCheck::NeedsRules { .. }
                ) {
                    need_rules = true;
                }
            }
        }

        let mut rules_by_key: HashMap<EntityKey, Vec<EntityPermission>> = HashMap::new();
        let mut db = if need_rules || need_draft_view {
            Some(self.repo.pool.acquire().await?)
        } else {
            None
        };
        if need_rules {
            let mut unique_keys: Vec<EntityKey> = Vec::new();
            let mut seen: HashSet<EntityKey> = HashSet::new();
            for entity in entities {
                for key in chain(entity) {
                    if seen.insert(key) {
                        unique_keys.push(key);
                    }
                }
            }
            let conn = db
                .as_mut()
                .ok_or(DomainError::Invalid("missing database connection"))?;
            let builder = JointPermissionBuilder(self.repo);
            for chunk in unique_keys.chunks(250) {
                for rule in builder.load_rules(conn, chunk).await? {
                    rules_by_key
                        .entry(EntityKey::new(rule.entity_id, rule.entity_type))
                        .or_default()
                        .push(rule);
                }
            }
        }

        for entity in entities {
            let mut entity_rules = Vec::new();
            if need_rules {
                for key in chain(entity) {
                    if let Some(rows) = rules_by_key.get(&key) {
                        entity_rules.extend(rows.iter().cloned());
                    }
                }
            }
            let mut flags = Vec::with_capacity(permissions.len());
            for &permission in permissions {
                if permission == Permission::View && entity.key.kind == EntityType::Page {
                    let conn = db
                        .as_mut()
                        .ok_or(DomainError::Invalid("missing database connection"))?;
                    if !self.repo.draft_visible_to(conn, self.user, entity).await? {
                        flags.push(false);
                        continue;
                    }
                }
                let allowed = match self.classify_ownable_permission(entity, permission)? {
                    OwnableCheck::Resolved(allowed) => allowed,
                    OwnableCheck::NeedsRules { action, fallback } => {
                        let status = EntityPermissionEvaluator::evaluate(
                            entity,
                            &entity_rules,
                            self.user.role_ids(),
                            false,
                            action,
                        )?;
                        status.map_or(fallback, PermissionStatus::allows)
                    }
                };
                flags.push(allowed);
            }
            out.insert(entity.key, flags);
        }
        Ok(out)
    }

    fn classify_ownable_permission(
        &self,
        entity: &Entity,
        permission: Permission,
    ) -> DomainResult<OwnableCheck> {
        let name = permission.as_str();
        let (prefix, action) = name.split_once('-').unwrap_or((entity.key.kind.as_str(), name));
        let base = format!("{prefix}-{action}");
        let allowed = self.user.has_name(&format!("{base}-all"))
            || (entity.owned_by == Some(self.user.id()) && self.user.has_name(&format!("{base}-own")));
        let action = match action {
            "view" => Permission::View,
            "create" => Permission::Create,
            "update" => Permission::Update,
            "delete" => Permission::Delete,
            _ if matches!(prefix, "restrictions" | "image" | "attachment" | "comment") => {
                return Ok(OwnableCheck::Resolved(allowed));
            }
            _ => return Err(DomainError::Invalid("expected an entity permission alias")),
        };
        if matches!(prefix, "image" | "attachment" | "comment") {
            return Ok(OwnableCheck::Resolved(allowed));
        }
        if self.user.is_admin() {
            return Ok(OwnableCheck::Resolved(true));
        }
        Ok(OwnableCheck::NeedsRules {
            action,
            fallback: allowed,
        })
    }

    pub(crate) async fn require(
        &self,
        db: &mut DbConn,
        entity: &Entity,
        permission: Permission,
    ) -> DomainResult<()> {
        if self.check_on(db, entity, permission).await? {
            Ok(())
        } else {
            Err(DomainError::Forbidden)
        }
    }

    /// Checks for a positive override assigned to one of this user's roles, optionally for one entity type.
    pub async fn check_user_has_entity_permission_on_any(
        &self,
        action: Permission,
        kind: Option<EntityType>,
    ) -> DomainResult<bool> {
        let col = action.column()?;
        let table = self.repo.table("entity_permissions");
        if self.user.role_ids().is_empty() {
            return Ok(false);
        }
        let mut q = QueryBuilder::new(format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {col}="));
        q.push_bind(true).push(" AND role_id IN (");
        self.bind_roles(&mut q);
        q.push(")");
        if let Some(kind) = kind {
            q.push(" AND entity_type=").push_bind(kind.as_str());
        }
        q.push(")");
        Ok(q.build_query_scalar().fetch_one(&self.repo.pool).await?)
    }

    fn bind_roles(&self, q: &mut QueryBuilder) {
        let mut list = q.separated(", ");
        for &role in self.user.role_ids() {
            list.push_bind(role);
        }
    }

    /// Appends entity and ancestor visibility predicates for entity alias `e`.
    ///
    /// ```no_run
    /// # use oxshelf_core::{auth::UserContext, db::QueryBuilder, permissions::PermissionApplicator, repository::Repository};
    /// # fn scope(repo: &Repository, actor: &UserContext) {
    /// let mut query = QueryBuilder::new("SELECT e.id FROM entities e WHERE TRUE");
    /// PermissionApplicator::new(repo, actor).restrict_entity_sql(&mut query);
    /// # }
    /// ```
    pub fn restrict_entity_sql(&self, query: &mut QueryBuilder) {
        self.joint_sql(query, "e.id", "e.type");
        self.restrict_page_ancestors_sql(query);
    }

    pub(crate) fn restrict_book_sql(&self, query: &mut QueryBuilder) {
        self.joint_sql(query, "b.id", "b.type");
    }

    pub(crate) fn restrict_shelf_sql(&self, query: &mut QueryBuilder) {
        self.joint_sql(query, "s.id", "s.type");
    }

    pub(crate) fn restrict_navigation_sql(&self, query: &mut QueryBuilder) {
        self.restrict_entity_sql(query);
        query.push(" AND (e.type NOT IN ('chapter','page') OR (b.id IS NOT NULL");
        self.restrict_book_sql(query);
        query.push("))");
    }

    // Graph and media reads require the chapter itself to be navigable, even
    // if a page-specific override would otherwise bypass the chapter's rule.
    pub(crate) fn restrict_page_chapter_sql(&self, q: &mut QueryBuilder) {
        self.restrict_chapter(q, "e");
    }

    fn restrict_chapter(&self, q: &mut QueryBuilder, alias: &'static str) {
        let entities = self.repo.table("entities");
        q.push(format!(
            " AND ({alias}.type<>'page' OR COALESCE({alias}.chapter_id,0)=0 OR EXISTS (
                SELECT 1 FROM {entities} pc WHERE pc.id={alias}.chapter_id AND pc.type='chapter'
                AND pc.book_id={alias}.book_id AND pc.deleted_at IS NULL"
        ));
        self.joint_sql(q, "pc.id", "pc.type");
        q.push("))");
    }

    // A closure row is only safe if its ancestor has a live published entity
    // and both it and its book are navigable to the viewer. Missing
    // ancestor records also fail the inner existence check.
    fn restrict_page_ancestors_sql(&self, q: &mut QueryBuilder) {
        self.restrict_ancestors(q, "e.id", "e.type");
    }

    fn restrict_ancestors(&self, q: &mut QueryBuilder, id: &'static str, kind: &'static str) {
        let entities = self.repo.table("entities");
        let pages = self.repo.table("entity_page_data");
        let closure = self.repo.table("oxshelf_page_ancestors");
        q.push(format!(
            " AND ({kind}<>'page' OR NOT EXISTS (SELECT 1 FROM {closure} ac
             WHERE ac.descendant_page_id={id} AND NOT EXISTS (
                 SELECT 1 FROM {entities} a
                 JOIN {pages} ap ON ap.page_id=a.id AND ap.draft=FALSE
                 JOIN {entities} ab ON ab.id=a.book_id AND ab.type='book' AND ab.deleted_at IS NULL
                 WHERE a.id=ac.ancestor_page_id AND a.type='page' AND a.deleted_at IS NULL"
        ));
        self.joint_sql(q, "a.id", "a.type");
        self.joint_sql(q, "ab.id", "ab.type");
        q.push(")))");
    }

    fn joint_sql(&self, query: &mut QueryBuilder, id: &'static str, kind: &'static str) {
        if self.user.role_ids().is_empty() {
            query.push(" AND FALSE");
            return;
        }
        let table = self.repo.table("joint_permissions");
        query
            .push(format!(
                " AND EXISTS (SELECT j.entity_id FROM {table} j WHERE j.entity_id="
            ))
            .push(id)
            .push(" AND j.entity_type=")
            .push(kind)
            .push(" AND j.role_id IN (");
        self.bind_roles(query);
        query
            .push(") GROUP BY j.entity_type, j.entity_id HAVING (MAX(j.status) IN (")
            .push_bind(PermissionStatus::ImplicitAllow as u8)
            .push(",")
            .push_bind(PermissionStatus::ExplicitAllow as u8)
            .push(") OR (MAX(j.owner_id)=")
            .push_bind(self.user.id())
            .push(" AND MAX(j.status)<>")
            .push_bind(PermissionStatus::ExplicitDeny as u8)
            .push(")))");
    }

    /// Appends an `AND` predicate allowing published and own-draft pages.
    /// Requires entity alias `e` and page data alias `p`, which may be left-joined for mixed queries.
    pub fn restrict_drafts_sql(&self, query: &mut QueryBuilder) {
        self.restrict_draft_owner_sql(query, "e.owned_by");
    }

    pub(crate) fn restrict_media_page_sql(&self, query: &mut QueryBuilder) {
        self.restrict_navigation_sql(query);
        self.restrict_draft_owner_sql(query, "e.created_by");
    }

    pub(crate) fn restrict_api_media_page_sql(&self, query: &mut QueryBuilder) {
        self.restrict_entity_sql(query);
        self.restrict_draft_owner_sql(query, "e.created_by");
        self.restrict_page_chapter_sql(query);
    }

    fn restrict_draft_owner_sql(&self, query: &mut QueryBuilder, user_column: &'static str) {
        query
            .push(" AND (e.type<>")
            .push_bind("page")
            .push(" OR p.draft=")
            .push_bind(false);
        if !self.user.is_guest() {
            query
                .push(" OR (p.draft=")
                .push_bind(true)
                .push(" AND ")
                .push(user_column)
                .push("=")
                .push_bind(self.user.id())
                .push(")");
        }
        query.push(")");
    }

    /// Appends an `AND` predicate for a polymorphic relation projected as `r.entity_id` and `r.entity_type`.
    /// Excludes all drafts and soft-deleted entities.
    pub fn restrict_entity_relation_sql(&self, query: &mut QueryBuilder) {
        self.restrict_relation(query, "r.entity_id", "r.entity_type");
    }

    /// Appends an `AND` predicate for a polymorphic relation projected as `r.entity_id` and `r.entity_type`,
    /// requiring parent-book visibility for chapters and pages in addition to entity visibility.
    /// Excludes all drafts and soft-deleted entities.
    ///
    /// ```no_run
    /// # use oxshelf_core::{auth::UserContext, db::QueryBuilder, permissions::PermissionApplicator, repository::Repository};
    /// # fn restrict_tags(repo: &Repository, actor: &UserContext) {
    /// let mut query = QueryBuilder::new("SELECT r.entity_id FROM tags r WHERE TRUE");
    /// PermissionApplicator::new(repo, actor).restrict_navigable_entity_relation_sql(&mut query);
    /// # }
    /// ```
    pub fn restrict_navigable_entity_relation_sql(&self, query: &mut QueryBuilder) {
        let entities = self.repo.table("entities");
        let pages = self.repo.table("entity_page_data");
        query.push(format!(
            " AND EXISTS (SELECT 1 FROM {entities} e \
             LEFT JOIN {pages} p ON p.page_id=e.id \
             LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL \
             WHERE e.id=r.entity_id AND e.type=r.entity_type \
             AND e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)"
        ));
        self.restrict_navigation_sql(query);
        query.push(")");
    }

    /// Appends an `AND` predicate for a page relation projected as `r.page_id`.
    /// Includes only visible pages in visible books, with drafts limited to their creator.
    pub fn restrict_page_relation_sql(&self, query: &mut QueryBuilder) {
        self.restrict_media_relation_sql(query, false);
    }

    pub(crate) fn restrict_media_relation_sql(&self, query: &mut QueryBuilder, strict: bool) {
        let entities = self.repo.table("entities");
        let pages = self.repo.table("entity_page_data");
        query.push(format!(
            " AND EXISTS (SELECT 1 FROM {entities} e JOIN {pages} p ON p.page_id=e.id \
             LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL \
             WHERE e.id=r.page_id AND e.type='page' AND e.deleted_at IS NULL"
        ));
        self.restrict_media_page_sql(query);
        if strict {
            self.restrict_page_chapter_sql(query);
        }
        query.push(")");
    }

    fn restrict_relation(&self, query: &mut QueryBuilder, id: &'static str, kind: &'static str) {
        self.joint_sql(query, id, kind);
        self.restrict_ancestors(query, id, kind);
        let entities = self.repo.table("entities");
        let pages = self.repo.table("entity_page_data");
        query.push(format!(
            " AND EXISTS (SELECT 1 FROM {entities} re LEFT JOIN {pages} rp ON rp.page_id=re.id WHERE re.id="
        ))
        .push(id)
        .push(" AND re.type=")
        .push(kind)
        .push(" AND re.deleted_at IS NULL AND (re.type<>'page' OR rp.draft=FALSE))");
    }
}

/// Updates entity override rules and their materialized view grants in one transaction.
pub struct PermissionsUpdater<'a>(&'a Repository);

impl<'a> PermissionsUpdater<'a> {
    /// Associates the updater with a repository namespace.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Replaces overrides with the supplied rules, ignoring unknown roles and owners.
    /// Omit role zero to inherit fallback permissions.
    pub async fn update_entity_permissions(
        &self,
        actor: &UserContext,
        key: EntityKey,
        rules: &[EntityPermissionRule],
        owner: Option<u32>,
    ) -> DomainResult<()> {
        self.write_entity_permissions(actor, key, Some(rules), None, owner, false)
            .await?;
        Ok(())
    }

    /// Applies a partial REST permissions change and returns the resulting configuration.
    ///
    /// ```no_run
    /// # async fn example(updater: &oxshelf_core::permissions::PermissionsUpdater<'_>, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::api_admin::ContentPermissionsPatch;
    /// let data = updater.patch_entity_permissions(actor, key, ContentPermissionsPatch::default()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn patch_entity_permissions(
        &self,
        actor: &UserContext,
        key: EntityKey,
        patch: crate::api_admin::ContentPermissionsPatch<'_>,
    ) -> DomainResult<serde_json::Value> {
        self.write_entity_permissions(actor, key, patch.roles, patch.fallback, patch.owner, true)
            .await
    }

    /// Reads the REST permissions configuration for a visible, administrable entity.
    ///
    /// ```no_run
    /// # async fn example(updater: &oxshelf_core::permissions::PermissionsUpdater<'_>, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let data = updater.read_entity_permissions(actor, key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn read_entity_permissions(
        &self,
        actor: &UserContext,
        key: EntityKey,
    ) -> DomainResult<serde_json::Value> {
        let entity = self
            .0
            .visible_entity(actor, key)
            .await?
            .ok_or(DomainError::NotFound)?;
        if !PermissionApplicator::new(self.0, actor)
            .check_ownable_user_access(&entity, Permission::RestrictionsManage)
            .await?
        {
            return Err(DomainError::Forbidden);
        }
        self.0
            .content_permission_resource(&mut self.0.pool.acquire().await?, &entity)
            .await
    }

    async fn write_entity_permissions(
        &self,
        actor: &UserContext,
        key: EntityKey,
        roles: Option<&[EntityPermissionRule]>,
        fallback: Option<Option<EntityPermissionRule>>,
        owner: Option<u32>,
        api: bool,
    ) -> DomainResult<serde_json::Value> {
        let repo = self.0;
        let mut tx = repo.begin_domain().await?;
        let mut entity = repo.lock_entity(&mut tx, key).await?;
        let access = PermissionApplicator::new(repo, actor);
        access.require(&mut tx, &entity, Permission::View).await?;
        if key.kind == EntityType::Page {
            repo.require_draft_owner(&mut tx, actor, &entity).await?;
            repo.require_page_hierarchy_on(&mut tx, actor, key.id).await?;
        }
        access
            .require(&mut tx, &entity, Permission::RestrictionsManage)
            .await?;
        if api {
            let table = repo.table("entity_permissions");
            let mut rules: Vec<EntityPermissionRule> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT role_id,\"view\",\"create\",\"update\",\"delete\" FROM {table} WHERE entity_id=? AND entity_type=?"
            ))).bind(key.id).bind(key.kind.as_str()).fetch_all(&mut *tx).await?;
            if let Some(roles) = roles {
                rules.retain(|rule| rule.role_id == 0);
                rules.extend(roles.iter().copied().filter(|rule| rule.role_id != 0));
            }
            if let Some(fallback) = fallback {
                rules.retain(|rule| rule.role_id != 0);
                rules.extend(fallback.map(|rule| EntityPermissionRule { role_id: 0, ..rule }));
            }
            if roles.is_some() || fallback.is_some() {
                self.replace(&mut tx, key, &rules).await?;
            }
        } else if let Some(roles) = roles {
            self.replace(&mut tx, key, roles).await?;
        }
        let mut owner_changed = false;
        if let Some(owner) = owner {
            let entities = repo.table("entities");
            let users = repo.table("users");
            let res = crate::db::query(AssertSqlSafe(format!("UPDATE {entities} SET owned_by=?, updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=? AND EXISTS (SELECT 1 FROM {users} WHERE id=?)")))
                .bind(owner).bind(key.id).bind(key.kind.as_str()).bind(owner).execute(&mut *tx).await?;
            owner_changed = res.rows_affected() > 0 && entity.owned_by != Some(owner);
        }
        JointPermissionBuilder(repo)
            .rebuild(&mut tx, Some(key), None)
            .await?;
        let activity = repo
            .record_activity(&mut tx, actor.id(), "permissions_update", key, "")
            .await?;
        if owner_changed {
            repo.emit_entity_event(&mut tx, EntityEvent::Updated(&entity))
                .await?;
        }
        let response = if api {
            if owner_changed {
                entity.owned_by = owner;
            }
            repo.content_permission_resource(&mut tx, &entity).await?
        } else {
            serde_json::Value::Null
        };
        repo.commit_with_activities(tx, [&activity]).await?;
        Ok(response)
    }

    async fn replace(
        &self,
        db: &mut DbConn,
        key: EntityKey,
        rules: &[EntityPermissionRule],
    ) -> DomainResult<()> {
        let table = self.0.table("entity_permissions");
        let roles = self.0.table("roles");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *db)
        .await?;
        let mut seen = HashSet::new();
        for r in rules.iter().filter(|r| seen.insert(r.role_id)) {
            crate::db::query(AssertSqlSafe(format!("INSERT INTO {table} (entity_id, entity_type, role_id, \"view\", \"create\", \"update\", \"delete\") SELECT ?,?,?,?,?,?,? WHERE ?=? OR EXISTS (SELECT 1 FROM {roles} WHERE id=?)")))
                .bind(key.id).bind(key.kind.as_str()).bind(r.role_id).bind(r.view).bind(r.create).bind(r.update).bind(r.delete)
                .bind(r.role_id).bind(0u32).bind(r.role_id).execute(&mut *db).await?;
        }
        Ok(())
    }

    /// Copies shelf overrides to each active book whose restrictions the actor can manage.
    pub async fn copy_shelf_permissions_to_books(
        &self,
        actor: &UserContext,
        shelf_id: u64,
    ) -> DomainResult<usize> {
        let repo = self.0;
        let mut tx = repo.begin_domain().await?;
        let shelf = repo
            .lock_entity(&mut tx, EntityKey::new(shelf_id, EntityType::Shelf))
            .await?;
        let access = PermissionApplicator::new(repo, actor);
        access.require(&mut tx, &shelf, Permission::View).await?;
        access
            .require(&mut tx, &shelf, Permission::RestrictionsManage)
            .await?;
        let builder = JointPermissionBuilder(repo);
        let rules: Vec<_> = builder
            .load_rules(&mut tx, &[shelf.key])
            .await?
            .into_iter()
            .map(|r| r.rule)
            .collect();
        let entities = repo.table("entities");
        let membership = repo.table("bookshelves_books");
        let books: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!("SELECT e.* FROM {entities} e JOIN {membership} b ON b.book_id=e.id WHERE e.type=? AND e.deleted_at IS NULL AND b.bookshelf_id=? ORDER BY e.id FOR UPDATE")))
            .bind("book").bind(shelf_id).fetch_all(&mut *tx).await?;
        let mut activities = Vec::new();
        for book in books {
            if access
                .check_on(&mut tx, &book, Permission::RestrictionsManage)
                .await?
            {
                self.replace(&mut tx, book.key, &rules).await?;
                builder.rebuild(&mut tx, Some(book.key), None).await?;
                activities.push(
                    repo.record_activity(&mut tx, actor.id(), "permissions_update", book.key, "")
                        .await?,
                );
            }
        }
        repo.commit_with_activities(tx, &activities).await?;
        Ok(activities.len())
    }
}

impl PermissionsUpdater<'_> {
    /// Reads the explicit overrides used to populate an authorized editing form.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let rules = oxshelf_core::permissions::PermissionsUpdater::new(repo).entity_rules(actor, key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn entity_rules(
        &self,
        actor: &UserContext,
        key: EntityKey,
    ) -> DomainResult<Vec<EntityPermissionRule>> {
        let entity = self
            .0
            .visible_entity(actor, key)
            .await?
            .ok_or(DomainError::NotFound)?;
        if !PermissionApplicator::new(self.0, actor)
            .check_ownable_user_access(&entity, Permission::RestrictionsManage)
            .await?
        {
            return Err(DomainError::Forbidden);
        }
        let table = self.0.table("entity_permissions");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT role_id, \"view\", \"create\", \"update\", \"delete\" FROM {table} WHERE entity_id=? AND entity_type=? ORDER BY role_id"
        )))
        .bind(key.id).bind(key.kind.as_str()).fetch_all(&self.0.pool).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fallback_stops_walk_and_role_grants_win_on_the_same_level() -> DomainResult<()> {
        let page = Entity {
            key: EntityKey::new(1, EntityType::Page),
            name: "Page".into(),
            slug: "page".into(),
            book_id: Some(1),
            chapter_id: Some(1),
            priority: None,
            created_by: None,
            updated_by: None,
            owned_by: None,
            created_at: None,
            updated_at: None,
            deleted_at: None,
        };
        let row = |entity_type, role_id, view| EntityPermission {
            entity_id: 1,
            entity_type,
            rule: EntityPermissionRule {
                role_id,
                view,
                ..Default::default()
            },
        };
        let overrides = [
            row(EntityType::Book, 10, true),
            row(EntityType::Chapter, 0, false),
            row(EntityType::Page, 30, true),
            row(EntityType::Page, 20, false),
        ];
        let eval = MassEntityPermissionEvaluator::new(&overrides);
        assert_eq!(
            eval.evaluate(&page, &[10], false, Permission::View)?,
            Some(PermissionStatus::ImplicitDeny)
        );
        assert_eq!(
            eval.evaluate(&page, &[10, 20], false, Permission::View)?,
            Some(PermissionStatus::ExplicitDeny)
        );
        assert_eq!(
            eval.evaluate(&page, &[10, 20, 30], false, Permission::View)?,
            Some(PermissionStatus::ExplicitAllow)
        );
        assert_eq!(
            eval.evaluate(&page, &[], true, Permission::View)?,
            Some(PermissionStatus::ExplicitAllow)
        );
        Ok(())
    }
}
