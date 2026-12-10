use crate::{
    DomainResult,
    auth::UserContext,
    entities::{EntityMeta, VisibleActivity},
    models::{EntityKey, EntityType},
    permissions::PermissionApplicator,
    repository::Repository,
};
use serde::Serialize;

/// Visibility-filtered content queries for built-in layout blocks.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
/// let blocks = oxshelf_core::theming::ViewBlockContent::new(repo, actor);
/// let recently_viewed = blocks.recently_viewed(None, 10).await?;
/// # Ok(())
/// # }
/// ```
pub struct ViewBlockContent<'a> {
    repo: &'a Repository,
    actor: &'a UserContext,
}

/// An activity event with its author, for the recent activity view block.
#[derive(sqlx::FromRow)]
pub struct ViewBlockActivity {
    /// Visible event and target entity.
    #[sqlx(flatten)]
    pub event: VisibleActivity,
    /// ID of the user who caused the event.
    pub author_id: Option<i32>,
}
crate::db::row_projection!(ViewBlockActivity {
    event => (flatten),
    author_id,
});

impl<'a> ViewBlockContent<'a> {
    /// Binds block queries to the requesting user.
    pub fn new(repo: &'a Repository, actor: &'a UserContext) -> Self {
        Self { repo, actor }
    }

    /// Lists the member's latest viewed entities, optionally limited to a single type.
    ///
    /// ```no_run
    /// # async fn example(blocks: &oxshelf_core::theming::ViewBlockContent<'_>) -> oxshelf_core::DomainResult<()> {
    /// let recent = blocks.recently_viewed(None, 10).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn recently_viewed(
        &self,
        kind: Option<EntityType>,
        limit: u32,
    ) -> DomainResult<Vec<EntityMeta>> {
        if self.actor.is_guest() {
            return Ok(Vec::new());
        }
        let views = self.repo.table("views");
        let mut query = self
            .repo
            .metadata_from("e.*, b.slug AS book_slug, FALSE AS draft, '' AS excerpt", false);
        query.push(" AND (e.type<>'page' OR p.draft=FALSE)");
        if let Some(kind) = kind {
            query.push(" AND e.type=").push_bind(kind.as_str());
        }
        query.push(format!(" AND EXISTS (SELECT 1 FROM {views} v WHERE v.viewable_id=e.id AND v.viewable_type=e.type AND v.user_id="))
            .push_bind(self.actor.id()).push(")");
        let access = PermissionApplicator::new(self.repo, self.actor);
        access.restrict_navigation_sql(&mut query);
        access.restrict_page_ancestors_sql(&mut query);
        query.push(format!(" ORDER BY (SELECT MAX(v.updated_at) FROM {views} v WHERE v.viewable_id=e.id AND v.viewable_type=e.type AND v.user_id="))
            .push_bind(self.actor.id()).push(")").push(self.repo.kind().desc()).push(", e.id DESC LIMIT ").push_bind(limit.min(20));
        Ok(query.build_query_as().fetch_all(&self.repo.pool).await?)
    }

    /// Lists the current member's own visible page drafts, most recently updated first.
    ///
    /// ```no_run
    /// # async fn example(blocks: &oxshelf_core::theming::ViewBlockContent<'_>) -> oxshelf_core::DomainResult<()> {
    /// let drafts = blocks.recent_drafts().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn recent_drafts(&self) -> DomainResult<Vec<EntityMeta>> {
        if self.actor.is_guest() {
            return Ok(Vec::new());
        }
        let mut query = self
            .repo
            .metadata_from("e.*, b.slug AS book_slug, TRUE AS draft, '' AS excerpt", false);
        query
            .push(" AND e.type='page' AND p.draft=TRUE AND e.created_by=")
            .push_bind(self.actor.id());
        let access = PermissionApplicator::new(self.repo, self.actor);
        access.restrict_navigation_sql(&mut query);
        access.restrict_page_ancestors_sql(&mut query);
        query
            .push(" ORDER BY e.updated_at")
            .push(self.repo.kind().desc())
            .push(", e.id DESC LIMIT 6");
        Ok(query.build_query_as().fetch_all(&self.repo.pool).await?)
    }

    /// Lists visible shelves containing the given book.
    pub async fn book_shelves(&self, book: u64) -> DomainResult<Vec<EntityMeta>> {
        let shelves = self.repo.table("bookshelves_books");
        let mut query = self
            .repo
            .metadata_from("e.*, b.slug AS book_slug, FALSE AS draft, '' AS excerpt", false);
        query.push(format!(" AND e.type='bookshelf' AND EXISTS (SELECT 1 FROM {shelves} s WHERE s.bookshelf_id=e.id AND s.book_id="))
            .push_bind(book).push(")");
        PermissionApplicator::new(self.repo, self.actor).restrict_navigation_sql(&mut query);
        query.push(" ORDER BY e.name, e.id");
        Ok(query.build_query_as().fetch_all(&self.repo.pool).await?)
    }

    /// Lists recent visible activity, globally or scoped to the target and its book descendants.
    ///
    /// ```no_run
    /// # async fn example(blocks: &oxshelf_core::theming::ViewBlockContent<'_>) -> oxshelf_core::DomainResult<()> {
    /// let activity = blocks.activity(None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn activity(&self, scope: Option<EntityKey>) -> DomainResult<Vec<ViewBlockActivity>> {
        let mut query = self.repo.metadata_from(
            "e.*, b.slug AS book_slug, FALSE AS draft, '' AS excerpt, a.type AS event, a.created_at AS happened_at, a.user_id AS author_id", true);
        query.push(" AND (e.type<>'page' OR p.draft=FALSE)");
        if let Some(scope) = scope {
            query
                .push(" AND ((e.type=")
                .push_bind(scope.kind.as_str())
                .push(" AND e.id=")
                .push_bind(scope.id)
                .push(")");
            if scope.kind == EntityType::Book {
                query
                    .push(" OR (e.type IN ('chapter','page') AND e.book_id=")
                    .push_bind(scope.id)
                    .push(")");
            }
            query.push(")");
        }
        PermissionApplicator::new(self.repo, self.actor).restrict_navigation_sql(&mut query);
        query
            .push(" ORDER BY a.created_at")
            .push(self.repo.kind().desc())
            .push(", a.id DESC LIMIT ")
            .push_bind(if scope.is_some() { 20u32 } else { 10u32 });
        Ok(query.build_query_as().fetch_all(&self.repo.pool).await?)
    }
}

/// A page heading projected into the navigation block.
#[derive(Serialize)]
pub struct PageHeading {
    level: u8,
    link: String,
    text: String,
}

/// Extracts page navigation headings, with levels relative to the shallowest heading.
///
/// ```
/// use oxshelf_core::theming::page_headings;
/// assert_eq!(page_headings("<h2 id=\"topic\">Topic</h2>").len(), 1);
/// ```
pub fn page_headings(html: &str) -> Vec<PageHeading> {
    let document = dom_query::Document::fragment(html);
    let mut headings = document
        .select("h1,h2,h3,h4,h5,h6")
        .nodes()
        .iter()
        .filter_map(|node| {
            let level = node.node_name()?.get(1..)?.parse::<u8>().ok()?;
            let text = node
                .text()
                .replace('\u{a0}', " ")
                .trim()
                .chars()
                .take(100)
                .collect::<String>();
            (!text.is_empty()).then(|| PageHeading {
                level,
                text,
                link: format!("#{}", node.attr("id").unwrap_or_default()),
            })
        })
        .collect::<Vec<_>>();
    if let Some(min) = headings.iter().map(|heading| heading.level).min() {
        for heading in &mut headings {
            heading.level -= min - 1;
        }
    }
    headings
}
