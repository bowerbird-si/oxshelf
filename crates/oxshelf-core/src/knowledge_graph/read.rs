use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    db::{DbConn, QueryBuilder, query_as},
    models::{Entity, EntityKey, EntityType, Page},
    permissions::PermissionApplicator,
    repository::Repository,
};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use std::collections::{HashSet, VecDeque};
use time::OffsetDateTime;

use super::WorkflowStatus;

/// A viewer-filtered neighborhood with directed, deduplicated edges.
///
/// ```
/// # fn example(graph: oxshelf_core::knowledge_graph::KnowledgeGraph) {
/// let _ = (graph.nodes(), graph.edges());
/// # }
/// ```
#[derive(Debug)]
pub struct KnowledgeGraph {
    nodes: Vec<Entity>,
    edges: Vec<(EntityKey, EntityKey)>,
    edge_types: Vec<&'static str>,
}

impl KnowledgeGraph {
    /// The visible root and its admitted neighbors, in breadth-first order.
    ///
    /// ```
    /// # fn example(graph: oxshelf_core::knowledge_graph::KnowledgeGraph) {
    /// assert!(graph.nodes().len() <= 64);
    /// # }
    /// ```
    pub fn nodes(&self) -> &[Entity] {
        &self.nodes
    }

    /// Directed source and target pairs. All endpoints are included in the nodes.
    ///
    /// ```
    /// # fn example(graph: oxshelf_core::knowledge_graph::KnowledgeGraph) {
    /// assert!(graph.edges().len() <= 128);
    /// # }
    /// ```
    pub fn edges(&self) -> &[(EntityKey, EntityKey)] {
        &self.edges
    }
    /// The reference sources for each edge in the same order as [Self::edges].
    ///
    /// ```
    /// # fn example(graph: &oxshelf_core::knowledge_graph::KnowledgeGraph) {
    /// assert_eq!(graph.edges().len(), graph.edge_types().len());
    /// # }
    /// ```
    pub fn edge_types(&self) -> &[&'static str] {
        &self.edge_types
    }
}

/// Plain text and visible navigation details suitable for rendering a page preview.
///
/// ```
/// # fn example(preview: oxshelf_core::knowledge_graph::HoverPreview) {
/// println!("{}", preview.title());
/// # }
/// ```
#[derive(Debug)]
pub struct HoverPreview {
    title: String,
    breadcrumbs: Vec<Entity>,
    excerpt: String,
    status: Option<WorkflowStatus>,
    updated_at: Option<OffsetDateTime>,
    etag: String,
}

impl HoverPreview {
    /// The page title.
    ///
    /// ```
    /// # fn example(preview: &oxshelf_core::knowledge_graph::HoverPreview) {
    /// let title = preview.title();
    /// # }
    /// ```
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The visible book, chapter, and ancestor pages, in navigation order.
    ///
    /// ```
    /// # fn example(preview: &oxshelf_core::knowledge_graph::HoverPreview) {
    /// let path = preview.breadcrumbs();
    /// # }
    /// ```
    pub fn breadcrumbs(&self) -> &[Entity] {
        &self.breadcrumbs
    }

    /// Up to 280 characters of plain text, to be escaped when rendered as HTML.
    ///
    /// ```
    /// # fn example(preview: &oxshelf_core::knowledge_graph::HoverPreview) {
    /// assert!(preview.excerpt().chars().count() <= 280);
    /// # }
    /// ```
    pub fn excerpt(&self) -> &str {
        &self.excerpt
    }

    /// Editorial status, if set.
    ///
    /// ```
    /// # fn example(preview: &oxshelf_core::knowledge_graph::HoverPreview) {
    /// let status = preview.workflow_status();
    /// # }
    /// ```
    pub fn workflow_status(&self) -> Option<WorkflowStatus> {
        self.status
    }

    /// The newest content or metadata change.
    ///
    /// ```
    /// # fn example(preview: &oxshelf_core::knowledge_graph::HoverPreview) {
    /// let changed = preview.updated_at();
    /// # }
    /// ```
    pub fn updated_at(&self) -> Option<OffsetDateTime> {
        self.updated_at
    }

    /// Opaque version token for a previously authorized view.
    ///
    /// ```
    /// # fn example(preview: &oxshelf_core::knowledge_graph::HoverPreview) {
    /// assert_eq!(preview.etag().len(), 64);
    /// # }
    /// ```
    pub fn etag(&self) -> &str {
        &self.etag
    }
}

impl Repository {
    /// Finds up to twenty published, hierarchy-visible pages for wikilink completion.
    /// Each row contains (page ID, page name, page slug, book name, book slug).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let entries = repo.editor_wikilink_candidates(actor, "Guide").await?;
    /// assert!(entries.len() <= 20);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn editor_wikilink_candidates(
        &self,
        actor: &UserContext,
        search: &str,
    ) -> DomainResult<Vec<(u64, String, String, String, String)>> {
        actor.require_editor_grant()?;
        const LIMIT: usize = 20;
        const BATCH: i64 = 64;
        let mut out = Vec::with_capacity(LIMIT);
        let mut offset = 0i64;
        while out.len() < LIMIT {
            let mut query = QueryBuilder::new("SELECT e.id,e.name,e.slug,b.name,b.slug");
            self.graph_visible_from(&mut query, actor);
            PermissionApplicator::new(self, actor).restrict_page_chapter_sql(&mut query);
            query.push(" AND e.type='page' AND ");
            self.kind().contains_text(&mut query, "e.name", search, true);
            query.push(" ORDER BY e.name,e.id LIMIT ");
            query.push_bind(BATCH);
            query.push(" OFFSET ");
            query.push_bind(offset);
            let rows: Vec<(u64, String, String, String, String)> =
                query.build_query_as().fetch_all(&self.pool).await?;
            let count = rows.len();
            for row in rows {
                let target = format!("{}/{}", row.4, row.1);
                let probe = format!("[[{target}]]");
                if crate::knowledge_graph::valid_doc_wikilink(&target, None)
                    && crate::knowledge_graph::parse_wikilinks(&probe)
                        .first()
                        .is_some_and(|link| link.raw_target() == target && link.heading().is_none())
                {
                    out.push(row);
                    if out.len() == LIMIT {
                        break;
                    }
                }
            }
            if count < BATCH as usize {
                break;
            }
            offset = offset.saturating_add(BATCH);
        }
        Ok(out)
    }

    pub(crate) fn graph_visible_from(&self, q: &mut QueryBuilder, viewer: &UserContext) {
        self.graph_from(q, viewer, false);
    }

    pub(crate) fn graph_from(&self, q: &mut QueryBuilder, viewer: &UserContext, own_drafts: bool) {
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        q.push(format!(
            " FROM {e} e
             LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
             LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
             WHERE e.deleted_at IS NULL"
        ));
        self.graph_restrict(q, viewer, own_drafts);
    }

    fn graph_restrict(&self, q: &mut QueryBuilder, viewer: &UserContext, own_drafts: bool) {
        let access = PermissionApplicator::new(self, viewer);
        access.restrict_navigation_sql(q);
        if own_drafts {
            access.restrict_drafts_sql(q);
        } else {
            q.push(" AND (e.type<>'page' OR p.draft=FALSE)");
        }
    }

    // Keep BookStack's flat-page mutation contract. For a nested page, the
    // complete chain (and its book) must also be visible under the domain lock.
    pub(crate) async fn require_page_hierarchy_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
    ) -> DomainResult<()> {
        if self.page_parent_on(db, page).await?.is_some() {
            self.require_graph_page_on(db, actor, page).await?;
        }
        Ok(())
    }

    pub(crate) async fn require_graph_page_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
    ) -> DomainResult<()> {
        let mut q = QueryBuilder::new("SELECT e.id");
        self.graph_from(&mut q, actor, true);
        q.push(" AND e.type='page' AND e.id=").push_bind(page);
        q.build_query_scalar::<u64>()
            .fetch_optional(db)
            .await?
            .ok_or(DomainError::NotFound)?;
        Ok(())
    }

    pub(crate) async fn graph_entity_on(
        &self,
        db: &mut DbConn,
        viewer: &UserContext,
        key: EntityKey,
    ) -> sqlx::Result<Option<Entity>> {
        let mut q = QueryBuilder::new("SELECT e.*");
        self.graph_visible_from(&mut q, viewer);
        q.push(" AND e.id=")
            .push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str());
        q.build_query_as().fetch_optional(db).await
    }

    pub(crate) async fn published_page_visible_on(
        &self,
        db: &mut DbConn,
        viewer: &UserContext,
        id: u64,
    ) -> sqlx::Result<bool> {
        let mut q = QueryBuilder::new("SELECT e.id");
        self.graph_visible_from(&mut q, viewer);
        PermissionApplicator::new(self, viewer).restrict_page_chapter_sql(&mut q);
        q.push(" AND e.type='page' AND e.id=").push_bind(id);
        Ok(q.build_query_scalar::<u64>().fetch_optional(db).await?.is_some())
    }

    /// Finds an entity only if its identity is visible in the knowledge graph.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let visible = repo.visible_graph_entity(viewer, key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_graph_entity(
        &self,
        viewer: &UserContext,
        key: EntityKey,
    ) -> DomainResult<Option<Entity>> {
        let mut db = self.pool.acquire().await?;
        Ok(self.graph_entity_on(&mut db, viewer, key).await?)
    }

    /// Revalidates a bounded set of page IDs before returning them to a client.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let visible = repo.visible_graph_page_ids(viewer, &[7, 11]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_graph_page_ids(
        &self,
        viewer: &UserContext,
        ids: &[u64],
    ) -> DomainResult<HashSet<u64>> {
        let mut visible = HashSet::new();
        for ids in ids.chunks(64) {
            let mut q = QueryBuilder::new("SELECT e.id");
            self.graph_visible_from(&mut q, viewer);
            q.push(" AND e.type='page' AND e.id IN (");
            let mut values = q.separated(",");
            for id in ids {
                values.push_bind(*id);
            }
            values.push_unseparated(")");
            visible.extend(q.build_query_scalar::<u64>().fetch_all(&self.pool).await?);
        }
        Ok(visible)
    }

    /// Revalidates a bounded set of navigation-tree page IDs (including the actor's own drafts).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let visible = repo.visible_nav_page_ids(viewer, &[7, 11]).await?;
    /// let _ = visible;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_nav_page_ids(
        &self,
        viewer: &UserContext,
        ids: &[u64],
    ) -> DomainResult<HashSet<u64>> {
        let mut visible = HashSet::new();
        for ids in ids.chunks(64) {
            let mut q = QueryBuilder::new("SELECT e.id");
            self.graph_from(&mut q, viewer, true);
            q.push(" AND e.type='page' AND e.id IN (");
            let mut values = q.separated(",");
            for id in ids {
                values.push_bind(*id);
            }
            values.push_unseparated(")");
            visible.extend(q.build_query_scalar::<u64>().fetch_all(&self.pool).await?);
        }
        Ok(visible)
    }

    /// Returns whether `parent` has at least one direct sub-page visible in the navigation tree
    /// (matching the same owner-visible draft predicate used to render book trees).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let expandable = repo.has_visible_nav_sub_pages(viewer, 7).await?;
    /// let _ = expandable;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn has_visible_nav_sub_pages(
        &self,
        viewer: &UserContext,
        parent: u64,
    ) -> DomainResult<bool> {
        let mut db = self.pool.begin_snapshot().await?;
        let mut parent_q = QueryBuilder::new("SELECT e.id");
        self.graph_from(&mut parent_q, viewer, true);
        parent_q.push(" AND e.type='page' AND e.id=").push_bind(parent);
        if parent_q
            .build_query_scalar::<u64>()
            .fetch_optional(&mut *db)
            .await?
            .is_none()
        {
            db.commit().await?;
            return Ok(false);
        }
        let table = self.table("oxshelf_page_ancestors");
        let mut child_q = QueryBuilder::new("SELECT e.id");
        self.graph_from(&mut child_q, viewer, true);
        child_q
            .push(format!(
                " AND e.type='page' AND e.id IN (SELECT descendant_page_id FROM {table} WHERE ancestor_page_id="
            ))
            .push_bind(parent)
            .push(" AND depth=1) LIMIT 1");
        let found = child_q
            .build_query_scalar::<u64>()
            .fetch_optional(&mut *db)
            .await?
            .is_some();
        db.commit().await?;
        Ok(found)
    }

    pub(crate) async fn graph_export_page(
        &self,
        viewer: &UserContext,
        page: u64,
    ) -> sqlx::Result<Option<Page>> {
        let mut q = QueryBuilder::new("SELECT e.*,p.*");
        self.graph_from(&mut q, viewer, true);
        q.push(" AND e.type='page' AND e.id=").push_bind(page);
        q.build_query_as().fetch_optional(&self.pool).await
    }

    /// Returns visible parent pages from outermost to innermost. Returns
    /// `None` if the page itself or any required ancestor is not visible.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let parents = repo.page_ancestors(viewer, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn page_ancestors(&self, viewer: &UserContext, page: u64) -> DomainResult<Option<Vec<Entity>>> {
        let mut tx = self.begin_domain().await?;
        if self
            .graph_entity_on(&mut tx, viewer, EntityKey::new(page, EntityType::Page))
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let ancestors = self.graph_ancestors_on(&mut tx, viewer, page).await?;
        tx.commit().await?;
        Ok(Some(ancestors))
    }

    async fn graph_ancestors_on(
        &self,
        db: &mut DbConn,
        viewer: &UserContext,
        page: u64,
    ) -> sqlx::Result<Vec<Entity>> {
        let table = self.table("oxshelf_page_ancestors");
        let mut q = QueryBuilder::new("SELECT e.*");
        self.graph_visible_from(&mut q, viewer);
        q.push(format!(
            " AND e.type='page' AND e.id IN (SELECT ancestor_page_id FROM {table} WHERE descendant_page_id="
        ))
        .push_bind(page)
        .push(format!(
            ") ORDER BY (SELECT depth FROM {table} WHERE ancestor_page_id=e.id AND descendant_page_id="
        ))
        .push_bind(page)
        .push(") DESC");
        q.build_query_as().fetch_all(db).await
    }

    /// Returns visible sub-pages in the existing flat priority order.
    /// A hidden branch cannot contribute any rows.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let children = repo.sub_pages(viewer, 7, false).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn sub_pages(
        &self,
        viewer: &UserContext,
        parent: u64,
        recursive: bool,
    ) -> DomainResult<Option<Vec<Entity>>> {
        let mut tx = self.begin_domain().await?;
        if self
            .graph_entity_on(&mut tx, viewer, EntityKey::new(parent, EntityType::Page))
            .await?
            .is_none()
        {
            return Ok(None);
        }
        let table = self.table("oxshelf_page_ancestors");
        let mut q = QueryBuilder::new("SELECT e.*");
        self.graph_visible_from(&mut q, viewer);
        q.push(format!(
            " AND e.type='page' AND e.id IN (SELECT descendant_page_id FROM {table} WHERE ancestor_page_id="
        ))
        .push_bind(parent);
        if !recursive {
            q.push(" AND depth=1");
        }
        q.push(") ORDER BY e.priority")
            .push(self.kind().asc())
            .push(",e.id");
        let rows = q.build_query_as().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some(rows))
    }

    /// Returns a preview for a visible, published page, or `None` if its
    /// identity cannot be disclosed to the viewer.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let preview = repo.hover_preview(viewer, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn hover_preview(&self, viewer: &UserContext, page: u64) -> DomainResult<Option<HoverPreview>> {
        self.entity_hover_preview(viewer, EntityKey::new(page, EntityType::Page))
            .await
    }

    /// Returns plain text and a version token for a graph-visible entity of any kind.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let preview = repo.entity_hover_preview(viewer, key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn entity_hover_preview(
        &self,
        viewer: &UserContext,
        key: EntityKey,
    ) -> DomainResult<Option<HoverPreview>> {
        let mut tx = self.begin_domain().await?;
        let Some(entity) = self.graph_entity_on(&mut tx, viewer, key).await? else {
            return Ok(None);
        };
        let mut hash = Sha256::new();
        hash.update(b"oxshelf-hover-preview-v2\0");
        let (text, extension) = if key.kind == EntityType::Page {
            let row = self.page_on(&mut tx, key.id).await?;
            let extension = self.page_extension_on(&mut tx, key.id).await?;
            hash.update(row.revision_count.to_be_bytes());
            hash.update(Sha256::digest(row.html.as_bytes()));
            hash.update(Sha256::digest(row.markdown.as_bytes()));
            hash.update(format!("{extension:?}").as_bytes());
            (crate::entities::plain_text(&row.html), extension)
        } else {
            let table = self.table("entity_container_data");
            let data: crate::models::ContainerData = query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_one(&mut *tx)
            .await?;
            hash.update(Sha256::digest(data.description.as_bytes()));
            hash.update(Sha256::digest(data.description_html.as_bytes()));
            (data.description, None)
        };
        let mut breadcrumbs = Vec::new();
        for (id, kind) in [
            (entity.book_id, EntityType::Book),
            (entity.chapter_id, EntityType::Chapter),
        ] {
            if let Some(id) = id.filter(|id| *id != 0)
                && let Some(parent) = self
                    .graph_entity_on(&mut tx, viewer, EntityKey::new(id, kind))
                    .await?
            {
                breadcrumbs.push(parent);
            }
        }
        if key.kind == EntityType::Page {
            breadcrumbs.extend(self.graph_ancestors_on(&mut tx, viewer, key.id).await?);
        }
        for item in breadcrumbs.iter().chain(std::iter::once(&entity)) {
            self.preview_entity_version(&mut tx, &mut hash, item).await?;
        }
        let excerpt = text
            .split_whitespace()
            .enumerate()
            .flat_map(|(i, word)| (i > 0).then_some(' ').into_iter().chain(word.chars()))
            .take(280)
            .collect();
        let preview = HoverPreview {
            title: entity.name,
            breadcrumbs,
            excerpt,
            status: extension.as_ref().and_then(|e| e.workflow_status),
            updated_at: entity
                .updated_at
                .into_iter()
                .chain(extension.map(|e| e.updated_at))
                .max(),
            etag: hex::encode(hash.finalize()),
        };
        tx.commit().await?;
        Ok(Some(preview))
    }

    async fn preview_entity_version(
        &self,
        db: &mut DbConn,
        hash: &mut Sha256,
        entity: &Entity,
    ) -> sqlx::Result<()> {
        hash.update(format!("{entity:?}\0").as_bytes());
        let joint = self.table("joint_permissions");
        let grants: Vec<(u32, u8, Option<u32>)> = query_as(AssertSqlSafe(format!(
            "SELECT role_id,status,owner_id FROM {joint} WHERE entity_id=? AND entity_type=? ORDER BY role_id"
        )))
        .bind(entity.key.id)
        .bind(entity.key.kind.as_str())
        .fetch_all(&mut *db)
        .await?;
        hash.update(format!("{grants:?}\0").as_bytes());
        let rules = self.table("entity_permissions");
        let overrides: Vec<(u32, bool, bool, bool, bool)> = query_as(AssertSqlSafe(format!(
            "SELECT role_id,\"view\",\"create\",\"update\",\"delete\" FROM {rules}
             WHERE entity_id=? AND entity_type=? ORDER BY role_id"
        )))
        .bind(entity.key.id)
        .bind(entity.key.kind.as_str())
        .fetch_all(db)
        .await?;
        hash.update(format!("{overrides:?}\0").as_bytes());
        Ok(())
    }

    /// Traverses visible incoming and outgoing links one or two steps from a
    /// visible root. Limits are clamped to 64 nodes and 128 directed edges.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext, root: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let graph = repo.knowledge_graph(viewer, root, 2, 64, 128).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn knowledge_graph(
        &self,
        viewer: &UserContext,
        root: EntityKey,
        hops: u8,
        max_nodes: u16,
        max_edges: u16,
    ) -> DomainResult<Option<KnowledgeGraph>> {
        if !(1..=2).contains(&hops) || max_nodes == 0 {
            return Err(crate::DomainError::Invalid(
                "graph requires one or two hops and at least one node",
            ));
        }
        let mut tx = self.begin_domain().await?;
        let Some(root_entity) = self.graph_entity_on(&mut tx, viewer, root).await? else {
            return Ok(None);
        };
        let (max_nodes, max_edges) = (usize::from(max_nodes.min(64)), usize::from(max_edges.min(128)));
        let mut graph = KnowledgeGraph {
            nodes: vec![root_entity],
            edges: Vec::new(),
            edge_types: Vec::new(),
        };
        let mut queue = VecDeque::from([(root, 0)]);
        let mut known = HashSet::from([root]);
        let mut edges = HashSet::new();
        while let Some((key, depth)) = queue.pop_front() {
            if graph.edges.len() == max_edges {
                break;
            }
            for neighbor in self.graph_neighbors(&mut tx, viewer, key).await? {
                let other = neighbor.entity.key;
                if !known.contains(&other) {
                    if graph.nodes.len() == max_nodes {
                        continue;
                    }
                    known.insert(other);
                    graph.nodes.push(neighbor.entity);
                    if depth + 1 < hops {
                        queue.push_back((other, depth + 1));
                    }
                }
                for (edge, kind) in [
                    (neighbor.incoming != 0).then_some(((other, key), neighbor.incoming)),
                    (neighbor.outgoing != 0).then_some(((key, other), neighbor.outgoing)),
                ]
                .into_iter()
                .flatten()
                {
                    if edges.insert(edge) {
                        graph.edges.push(edge);
                        graph.edge_types.push(match kind {
                            1 => "reference",
                            2 => "wikilink",
                            _ => "both",
                        });
                    }
                    if graph.edges.len() == max_edges {
                        break;
                    }
                }
                if graph.edges.len() == max_edges {
                    break;
                }
            }
        }
        tx.commit().await?;
        Ok(Some(graph))
    }

    async fn graph_neighbors(
        &self,
        db: &mut DbConn,
        viewer: &UserContext,
        node: EntityKey,
    ) -> sqlx::Result<Vec<Neighbor>> {
        let refs = self.table("references");
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        let mut q = QueryBuilder::new("");
        if node.kind == EntityType::Page {
            self.projected_wiki_cte(&mut q, viewer, node, true);
            q.push(", ");
        } else {
            q.push("WITH ");
        }
        q.push(format!(
            "edges AS (SELECT to_id AS id,to_type AS type,0 AS incoming_ref,1 AS outgoing_ref,0 AS incoming_wiki,0 AS outgoing_wiki FROM {refs} WHERE from_id="
        ));
        q.push_bind(node.id)
            .push(" AND from_type=")
            .push_bind(node.kind.as_str())
            .push(format!(
                " UNION ALL SELECT from_id,from_type,1,0,0,0 FROM {refs} WHERE to_id="
            ))
            .push_bind(node.id)
            .push(" AND to_type=")
            .push_bind(node.kind.as_str());
        if node.kind == EntityType::Page {
            q.push(" UNION ALL SELECT from_page_id,'page',0,0,1,0 FROM projected_wiki WHERE target_id=")
                .push_bind(node.id);
            q.push(" UNION ALL SELECT target_id,'page',0,0,0,1 FROM projected_wiki WHERE from_page_id=")
                .push_bind(node.id);
        }
        q.push(format!(
            "), peers AS (SELECT id,type,MAX(incoming_ref)+2*MAX(incoming_wiki) AS incoming,MAX(outgoing_ref)+2*MAX(outgoing_wiki) AS outgoing FROM edges GROUP BY id,type)
             SELECT e.*,peers.incoming,peers.outgoing FROM peers
             JOIN {e} e ON e.id=peers.id AND e.type=peers.type
             LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
             LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id WHERE e.deleted_at IS NULL"
        ));
        self.graph_restrict(&mut q, viewer, false);
        q.push(" ORDER BY e.id,e.type LIMIT 128");
        q.build_query_as().fetch_all(db).await
    }
}

struct Neighbor {
    entity: Entity,
    incoming: i64,
    outgoing: i64,
}

crate::db::row_projection!(Neighbor { entity => (flatten), incoming, outgoing });
