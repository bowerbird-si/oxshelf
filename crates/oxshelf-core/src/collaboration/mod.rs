//! Permission-aware collaboration on published wiki content.
mod comment_tree;
mod comments;
mod personal;
mod preferences;
mod tags;

pub use comment_tree::{CommentBranch, CommentTree};
pub use comments::{Comment, CommentChange, CommentRepo, MentionParser};
pub use personal::{Favourites, WatchLevel, Watches};
pub use preferences::{Preference, save_preference, sort_columns};
pub(crate) use tags::write_tags;
pub use tags::{Tag, TagGroup, TagGroupCounts, TagRepo};

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::{Entity, EntityKey, Page},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};
use sqlx::{MySql, MySqlConnection, QueryBuilder};

async fn visible_on(
    repo: &Repository,
    db: &mut MySqlConnection,
    actor: &UserContext,
    key: EntityKey,
) -> DomainResult<Entity> {
    let entity = repo.lock_entity(db, key).await?;
    if !PermissionApplicator::new(repo, actor)
        .check_on(db, &entity, Permission::View)
        .await?
    {
        return Err(DomainError::NotFound);
    }
    Ok(entity)
}

fn require_member(actor: &UserContext) -> DomainResult<()> {
    if actor.is_guest() {
        Err(DomainError::Forbidden)
    } else {
        Ok(())
    }
}

// User input is literal text, not a SQL LIKE pattern.
fn like(value: &str) -> String {
    value.replace('!', "!!").replace('%', "!%").replace('_', "!_")
}

impl Repository {
    fn templates_query(&self, actor: &UserContext, projection: &'static str) -> QueryBuilder<MySql> {
        let entities = self.prefix.table("entities");
        let pages = self.prefix.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT {projection} FROM {entities} e JOIN {pages} p ON e.id=p.page_id WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=0 AND p.template=1"
        ));
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut q);
        q
    }

    /// Lists 10 visible templates by name, starting at an offset, plus a lookahead row.
    pub async fn visible_templates(
        &self,
        actor: &UserContext,
        search: &str,
        offset: u64,
    ) -> DomainResult<Vec<Entity>> {
        let mut q = self.templates_query(actor, "e.*");
        if !search.is_empty() {
            q.push(" AND e.name LIKE ")
                .push_bind(format!("%{}%", like(search)))
                .push(" ESCAPE '!'");
        }
        q.push(" ORDER BY e.name,e.id LIMIT 11 OFFSET ").push_bind(offset);
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Returns only published templates the actor can see, without distinguishing absent and private pages.
    pub async fn visible_template(&self, actor: &UserContext, id: u64) -> DomainResult<Option<Page>> {
        let mut q = self.templates_query(actor, "e.*,p.*");
        q.push(" AND e.id=").push_bind(id);
        Ok(q.build_query_as().fetch_optional(&self.pool).await?)
    }

    /// Returns at most 20 picker suggestions with name, ID, and profile slug only.
    pub async fn collaboration_users(
        &self,
        actor: &UserContext,
        mentions: bool,
        search: &str,
    ) -> DomainResult<Vec<(u32, String, String)>> {
        require_member(actor)?;
        let grants = if mentions {
            &[
                Permission::CommentCreateAll,
                Permission::CommentUpdateAll,
                Permission::CommentUpdateOwn,
            ]
        } else {
            &[
                Permission::UsersManage,
                Permission::RestrictionsManageOwn,
                Permission::RestrictionsManageAll,
            ]
        };
        if !grants.iter().any(|grant| actor.has(*grant)) {
            return Err(DomainError::Forbidden);
        }
        let users = self.prefix.table("users");
        let mut q = QueryBuilder::<MySql>::new(format!("SELECT id,name,slug FROM {users} WHERE TRUE"));
        if !search.is_empty() {
            q.push(" AND name LIKE ")
                .push_bind(format!("%{}%", like(search)))
                .push(" ESCAPE '!'");
        }
        q.push(" ORDER BY name,id LIMIT 20");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }
}
