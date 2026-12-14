use super::{require_member, visible_on};
use crate::db::QueryBuilder;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    entities::EntityMeta,
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};
use sqlx::AssertSqlSafe;

async fn visible_navigable_on(
    repo: &Repository,
    db: &mut crate::db::DbConn,
    actor: &UserContext,
    key: EntityKey,
) -> DomainResult<Entity> {
    let row = visible_on(repo, db, actor, key).await?;
    if matches!(key.kind, EntityType::Page | EntityType::Chapter) {
        let book = row.book_id.filter(|id| *id != 0).ok_or(DomainError::NotFound)?;
        visible_on(repo, db, actor, EntityKey::new(book, EntityType::Book)).await?;
    }
    Ok(row)
}

/// A user's saved entities.
pub struct Favourites<'a>(&'a Repository);

impl<'a> Favourites<'a> {
    /// Binds the favourite store to the repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Lists 20 visible favourites by the member's view count, plus a lookahead row.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let favourites = oxshelf_core::collaboration::Favourites::new(repo).list(actor, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list(&self, actor: &UserContext, offset: u64) -> DomainResult<Vec<EntityMeta>> {
        require_member(actor)?;
        let repo = self.0;
        let fav = repo.table("favourites");
        let entities = repo.table("entities");
        let pages = repo.table("entity_page_data");
        let views = repo.table("views");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.*,b.slug AS book_slug,FALSE AS draft,'' AS excerpt FROM (SELECT favouritable_id AS entity_id,favouritable_type AS entity_type,MAX(id) AS added FROM {fav} WHERE user_id="
        ));
        q.push_bind(actor.id()).push(format!(
            " GROUP BY favouritable_id,favouritable_type) r
              JOIN {entities} e ON e.id=r.entity_id AND e.type=r.entity_type
              LEFT JOIN {entities} b ON e.book_id=b.id AND b.type='book' AND b.deleted_at IS NULL
              LEFT JOIN {pages} p ON e.type='page' AND p.page_id=e.id
              LEFT JOIN (SELECT viewable_id,viewable_type,MAX(views) AS hits FROM {views} WHERE user_id="
        ));
        q.push_bind(actor.id()).push(
            " GROUP BY viewable_id,viewable_type) v ON v.viewable_id=e.id AND v.viewable_type=e.type
              WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)",
        );
        PermissionApplicator::new(repo, actor).restrict_navigation_sql(&mut q);
        q.push(" ORDER BY v.hits")
            .push(repo.kind().desc())
            .push(",r.added DESC LIMIT 21 OFFSET ")
            .push_bind(offset);
        Ok(q.build_query_as().fetch_all(&repo.pool).await?)
    }

    /// Adds or removes a visible entity, without creating duplicate favourites.
    pub async fn set(&self, actor: &UserContext, key: EntityKey, add: bool) -> DomainResult<Entity> {
        require_member(actor)?;
        let repo = self.0;
        let mut tx = repo.begin_domain_transaction().await?;
        let row = visible_navigable_on(repo, tx.conn(), actor, key).await?;
        let table = repo.table("favourites");
        let sql = if add {
            format!(
                "INSERT INTO {table} (user_id,favouritable_id,favouritable_type,created_at,updated_at) SELECT owner,target,kind,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM (SELECT ? AS owner,? AS target,? AS kind) v WHERE NOT EXISTS (SELECT 1 FROM {table} WHERE user_id=v.owner AND favouritable_id=v.target AND favouritable_type=v.kind)"
            )
        } else {
            format!("DELETE FROM {table} WHERE user_id=? AND favouritable_id=? AND favouritable_type=?")
        };
        crate::db::query(AssertSqlSafe(sql))
            .bind(actor.id())
            .bind(key.id)
            .bind(key.kind.as_str())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Checks whether an already-visible entity is a favourite for the current member.
    pub async fn contains(&self, actor: &UserContext, key: EntityKey) -> DomainResult<bool> {
        if actor.is_guest() {
            return Ok(false);
        }
        let table = self.0.table("favourites");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {table} WHERE user_id=? AND favouritable_id=? AND favouritable_type=?)"
        )))
        .bind(actor.id()).bind(key.id).bind(key.kind.as_str()).fetch_one(&self.0.pool).await?)
    }
}

/// A BookStack subscription level.
///
/// ```
/// use oxshelf_core::collaboration::WatchLevel;
/// assert_eq!("updates".parse::<WatchLevel>().ok(), Some(WatchLevel::Updates));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchLevel {
    /// Inherit from any watched parent, represented by no direct watch row.
    Default,
    /// Suppress all notifications.
    Ignore,
    /// Watch for new content.
    New,
    /// Watch for new content and updates.
    Updates,
    /// Watch for new content, updates, and comments.
    Comments,
}

impl std::str::FromStr for WatchLevel {
    type Err = DomainError;
    fn from_str(name: &str) -> DomainResult<Self> {
        match name {
            "default" => Ok(Self::Default),
            "ignore" => Ok(Self::Ignore),
            "new" => Ok(Self::New),
            "updates" => Ok(Self::Updates),
            "comments" => Ok(Self::Comments),
            _ => Err(DomainError::Invalid("invalid watch level")),
        }
    }
}

impl WatchLevel {
    /// Returns the form value for this level.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Ignore => "ignore",
            Self::New => "new",
            Self::Updates => "updates",
            Self::Comments => "comments",
        }
    }
}

/// A user's explicit notification subscriptions.
pub struct Watches<'a>(&'a Repository);

impl<'a> Watches<'a> {
    /// Binds the watch store to the repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Changes a member's watch preference for an entity they can view.
    pub async fn set(&self, actor: &UserContext, key: EntityKey, level: WatchLevel) -> DomainResult<Entity> {
        require_member(actor)?;
        actor.require(Permission::ReceiveNotifications)?;
        let repo = self.0;
        let mut tx = repo.begin_domain_transaction().await?;
        let row = visible_navigable_on(repo, tx.conn(), actor, key).await?;
        let table = repo.table("watches");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE user_id=? AND watchable_id=? AND watchable_type=?"
        )))
        .bind(actor.id())
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(tx.conn())
        .await?;
        let value: Option<u8> = match level {
            WatchLevel::Default => None,
            WatchLevel::Ignore => Some(0),
            WatchLevel::New => Some(1),
            WatchLevel::Updates => Some(2),
            WatchLevel::Comments => Some(3),
        };
        if let Some(value) = value {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (user_id,watchable_id,watchable_type,level,created_at,updated_at) VALUES (?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(actor.id()).bind(key.id).bind(key.kind.as_str()).bind(value).execute(tx.conn()).await?;
        }
        tx.commit().await?;
        Ok(row)
    }

    /// Returns a member's direct watch level for an already-visible entity.
    pub async fn level(&self, actor: &UserContext, key: EntityKey) -> DomainResult<WatchLevel> {
        let table = self.0.table("watches");
        let value: Option<u8> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT level FROM {table} WHERE user_id=? AND watchable_id=? AND watchable_type=? ORDER BY id DESC LIMIT 1"
        )))
        .bind(actor.id()).bind(key.id).bind(key.kind.as_str()).fetch_optional(&self.0.pool).await?;
        Ok(decode_watch_level(value))
    }

    /// Returns a member's inherited watch level from parent book/chapter containers
    /// (resolved in book then chapter order), ignoring any direct watch on `entity`.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, entity: &oxshelf_core::models::Entity) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::collaboration::Watches;
    /// let inherited = Watches::new(repo).inherited_level(actor, entity).await?;
    /// let _ = inherited;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn inherited_level(&self, actor: &UserContext, entity: &Entity) -> DomainResult<WatchLevel> {
        let mut effective = WatchLevel::Default;
        for parent in [
            entity
                .book_id
                .filter(|id| *id != 0)
                .map(|id| EntityKey::new(id, EntityType::Book)),
            entity
                .chapter_id
                .filter(|id| *id != 0)
                .map(|id| EntityKey::new(id, EntityType::Chapter)),
        ]
        .into_iter()
        .flatten()
        {
            if parent == entity.key {
                continue;
            }
            let level = self.level(actor, parent).await?;
            if level != WatchLevel::Default {
                effective = level;
            }
        }
        Ok(effective)
    }

    /// Returns a member's effective watch level for `entity`, resolving book, chapter,
    /// and direct entity watch rules in the same order as notification delivery.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, entity: &oxshelf_core::models::Entity) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::collaboration::Watches;
    /// let effective = Watches::new(repo).effective_level(actor, entity).await?;
    /// let _ = effective;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn effective_level(&self, actor: &UserContext, entity: &Entity) -> DomainResult<WatchLevel> {
        let direct = self.level(actor, entity.key).await?;
        if direct != WatchLevel::Default {
            return Ok(direct);
        }
        self.inherited_level(actor, entity).await
    }
}

fn decode_watch_level(value: Option<u8>) -> WatchLevel {
    match value {
        Some(0) => WatchLevel::Ignore,
        Some(1) => WatchLevel::New,
        Some(2) => WatchLevel::Updates,
        Some(3) => WatchLevel::Comments,
        _ => WatchLevel::Default,
    }
}
