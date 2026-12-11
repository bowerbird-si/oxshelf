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

use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::{Entity, EntityKey, Page},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};

async fn visible_on(
    repo: &Repository,
    db: &mut DbConn,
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
    if key.kind == crate::models::EntityType::Page {
        repo.require_page_hierarchy_on(db, actor, key.id).await?;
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
    fn templates_query(&self, actor: &UserContext, projection: &'static str) -> QueryBuilder {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT {projection} FROM {entities} e JOIN {pages} p ON e.id=p.page_id WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND p.template=TRUE"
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
            q.push(" AND LOWER(e.name) LIKE LOWER(")
                .push_bind(format!("%{}%", like(search)))
                .push(") ESCAPE '!'");
        }
        q.push(" ORDER BY e.name,e.id LIMIT 11 OFFSET ").push_bind(offset);
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Lists the first 25 published templates visible through the page's full hierarchy.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let options = repo.editor_templates(actor).await?;
    /// assert!(options.len() <= 25);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn editor_templates(&self, actor: &UserContext) -> DomainResult<Vec<Entity>> {
        let mut query = QueryBuilder::new("SELECT e.*");
        self.graph_visible_from(&mut query, actor);
        PermissionApplicator::new(self, actor).restrict_page_chapter_sql(&mut query);
        query.push(" AND e.type='page' AND p.template=TRUE ORDER BY e.name,e.id LIMIT 25");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Projects stored container defaults whose published pages are visible.
    ///
    /// ```no_run
    /// # use oxshelf_core::{auth::UserContext, repository::Repository};
    /// # async fn example(repo: &Repository, actor: &UserContext) -> oxshelf_core::DomainResult<()> {
    /// let visible = repo.project_template_ids(actor, &[42, 43]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn project_template_ids(
        &self,
        actor: &UserContext,
        ids: &[u64],
    ) -> DomainResult<std::collections::HashSet<u64>> {
        let mut visible = std::collections::HashSet::new();
        for ids in ids.chunks(64) {
            let mut query = QueryBuilder::new("SELECT e.id");
            self.graph_visible_from(&mut query, actor);
            PermissionApplicator::new(self, actor).restrict_page_chapter_sql(&mut query);
            query.push(" AND e.type='page' AND e.id IN (");
            let mut values = query.separated(", ");
            for id in ids {
                values.push_bind(*id);
            }
            values.push_unseparated(")");
            visible.extend(query.build_query_scalar::<u64>().fetch_all(&self.pool).await?);
        }
        Ok(visible)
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
        let users = self.table("users");
        let mut q = QueryBuilder::new(format!("SELECT id,name,slug FROM {users} WHERE TRUE"));
        if !search.is_empty() {
            q.push(" AND LOWER(name) LIKE LOWER(")
                .push_bind(format!("%{}%", like(search)))
                .push(") ESCAPE '!'");
        }
        q.push(" ORDER BY name,id LIMIT 20");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }
}
