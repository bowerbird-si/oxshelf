use crate::{
    DomainResult,
    db::{DbConn, QueryBuilder, query, query_as},
    hooks::EntityEvent,
    models::{EntityKey, EntityType},
    schema::TablePrefix,
};
use sqlx::AssertSqlSafe;
use std::collections::{HashMap, VecDeque};

use super::parser::{WikiLink, parse};

/// Resolution outcome. Trashed links retain their identity until permanent removal.
///
/// ```
/// use oxshelf_core::knowledge_graph::WikiLinkState;
/// assert_eq!(WikiLinkState::Deleted.as_str(), "deleted");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WikiLinkState {
    /// Exactly one target was selected.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WikiLinkState::Resolved;
    /// ```
    Resolved,
    /// More than one eligible page matched.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WikiLinkState::Ambiguous;
    /// ```
    Ambiguous,
    /// No eligible page matched.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WikiLinkState::Unresolved;
    /// ```
    Unresolved,
    /// The previously resolved target is no longer live.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WikiLinkState::Deleted;
    /// ```
    Deleted,
}

impl WikiLinkState {
    /// The portable database value.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::WikiLinkState::Resolved.as_str(), "resolved");
    /// ```
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Ambiguous => "ambiguous",
            Self::Unresolved => "unresolved",
            Self::Deleted => "deleted",
        }
    }
}

pub(crate) async fn on_event(
    db: &mut DbConn,
    prefix: &TablePrefix,
    event: EntityEvent<'_>,
) -> DomainResult<()> {
    let key = event.key();
    if matches!(event, EntityEvent::TagsSaved(_)) {
        return Ok(());
    }
    if key.kind == EntityType::Page && matches!(event, EntityEvent::PermanentlyDeleted(_)) {
        let table = prefix.quoted_table(db.kind(), "oxshelf_wikilinks");
        // Preserve the deleted marker even if a future cutover resets an
        // engine's identity sequence and the old number is reused.
        query(AssertSqlSafe(format!(
            "UPDATE {table} SET state='deleted',resolved_entity_id=NULL,resolved_entity_type=NULL,updated_at=CURRENT_TIMESTAMP
             WHERE resolved_entity_type='page' AND resolved_entity_id=?"
        ))).bind(key.id).execute(&mut *db).await?;
        return Ok(());
    }
    let table = prefix.quoted_table(db.kind(), "entities");
    if key.kind == EntityType::Page {
        type PageScope = (String, Option<u64>, Option<time::OffsetDateTime>, bool);
        let pages = prefix.quoted_table(db.kind(), "entity_page_data");
        let current: Option<PageScope> = query_as(AssertSqlSafe(format!(
            "SELECT e.name,e.book_id,e.deleted_at,p.draft FROM {table} e JOIN {pages} p ON p.page_id=e.id
             WHERE e.type='page' AND e.id=?"
        )))
        .bind(key.id)
        .fetch_optional(&mut *db)
        .await?;
        if current
            .as_ref()
            .is_some_and(|(_, _, deleted, draft)| deleted.is_none() && !draft)
        {
            rebuild_source(db, prefix, key).await?;
        }
        let previous = match event {
            EntityEvent::Updated(row) | EntityEvent::Moved(row) => Some(row),
            _ => None,
        };
        let current_name = current.as_ref().map(|(name, ..)| name.as_str());
        let target_changed = previous.is_none_or(|old| {
            current
                .as_ref()
                .is_some_and(|(name, book, _, _)| old.name != *name || old.book_id != *book)
        });
        if target_changed {
            let state = if current
                .as_ref()
                .is_some_and(|(_, _, deleted, draft)| deleted.is_none() && !draft)
            {
                WikiLinkState::Resolved
            } else {
                WikiLinkState::Deleted
            };
            transition_target(db, prefix, key.id, state).await?;
            if let Some(name) = current_name {
                refresh_pending(db, prefix, PendingScope::Name(name)).await?;
            }
            if let Some(old) = previous
                && Some(old.name.as_str()) != current_name
            {
                refresh_pending(db, prefix, PendingScope::Name(&old.name)).await?;
            }
        }
    } else if key.kind == EntityType::Book
        && matches!(event, EntityEvent::Updated(_) | EntityEvent::Restored(_))
    {
        refresh_pending(db, prefix, PendingScope::Qualified).await?;
    }
    Ok(())
}

pub(crate) async fn rebuild_source(
    db: &mut DbConn,
    prefix: &TablePrefix,
    key: EntityKey,
) -> DomainResult<()> {
    if key.kind != EntityType::Page {
        return Ok(());
    }
    let entities = prefix.quoted_table(db.kind(), "entities");
    let pages = prefix.quoted_table(db.kind(), "entity_page_data");
    let source: Option<(String, String, Option<u64>)> = query_as(AssertSqlSafe(format!(
        "SELECT p.markdown,p.html,e.book_id FROM {entities} e JOIN {pages} p ON p.page_id=e.id
         WHERE e.type='page' AND e.id=? AND e.deleted_at IS NULL AND p.draft=FALSE"
    )))
    .bind(key.id)
    .fetch_optional(&mut *db)
    .await?;
    let Some((markdown, html, book)) = source else {
        return Ok(());
    };
    let parsed = if markdown.is_empty() {
        parse(&html, false)
    } else {
        parse(&markdown, true)
    };

    let table = prefix.quoted_table(db.kind(), "oxshelf_wikilinks");
    type Existing = (
        u64,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<u64>,
        String,
    );
    let stored: Vec<Existing> = query_as(AssertSqlSafe(format!(
        "SELECT id,raw_target,target_book_slug,target_page_name,target_heading,alias,resolved_entity_id,state
         FROM {table} WHERE from_page_id=? ORDER BY id"
    )))
    .bind(key.id)
    .fetch_all(&mut *db)
    .await?;
    // Match repeat occurrences in order. An alias edit or moving a link in
    // the document must not redirect a previously resolved target.
    let mut previous: HashMap<String, VecDeque<_>> = HashMap::new();
    for (id, raw, qualified, page, heading, alias, target, state) in stored {
        previous
            .entry(raw)
            .or_default()
            .push_back((id, qualified, page, heading, alias, target, state));
    }
    for WikiLink {
        raw,
        book: qualified,
        page,
        heading,
        alias,
    } in parsed
    {
        if let Some((id, old_book, old_page, old_heading, old_alias, target, state)) =
            previous.get_mut(&raw).and_then(VecDeque::pop_front)
        {
            if old_alias != alias || old_book != qualified || old_page != page || old_heading != heading {
                query(AssertSqlSafe(format!(
                    "UPDATE {table} SET target_book_slug=?,target_page_name=?,target_heading=?,alias=?,
                     updated_at=CURRENT_TIMESTAMP WHERE id=?"
                )))
                .bind(qualified.as_deref())
                .bind(&page)
                .bind(heading.as_deref())
                .bind(alias.as_deref())
                .bind(id)
                .execute(&mut *db)
                .await?;
            }
            let (new_target, new_state) = if let Some(target) = target {
                (Some(target), bound_state(db, prefix, target).await?)
            } else if state == WikiLinkState::Deleted.as_str() {
                (None, WikiLinkState::Deleted)
            } else {
                resolve(db, prefix, book, qualified.as_deref(), &page).await?
            };
            if target != new_target || state != new_state.as_str() {
                save_resolution(db, &table, id, new_target, new_state).await?;
            }
        } else {
            let (target, state) = resolve(db, prefix, book, qualified.as_deref(), &page).await?;
            query(AssertSqlSafe(format!(
                "INSERT INTO {table}
                 (from_page_id,raw_target,target_book_slug,target_page_name,target_heading,alias,resolved_entity_id,resolved_entity_type,state)
                 VALUES (?,?,?,?,?,?,?,?,?)"
            ))).bind(key.id).bind(&raw).bind(qualified.as_deref()).bind(&page).bind(heading.as_deref())
                .bind(alias.as_deref()).bind(target).bind(target.map(|_| "page")).bind(state.as_str())
                .execute(&mut *db).await?;
        }
    }
    for (id, ..) in previous.into_values().flatten() {
        query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

async fn bound_state(db: &mut DbConn, prefix: &TablePrefix, page: u64) -> sqlx::Result<WikiLinkState> {
    let entities = prefix.quoted_table(db.kind(), "entities");
    let pages = prefix.quoted_table(db.kind(), "entity_page_data");
    let live: bool = crate::db::query_scalar(AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM {entities} e JOIN {pages} p ON p.page_id=e.id
         WHERE e.id=? AND e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE)"
    )))
    .bind(page)
    .fetch_one(db)
    .await?;
    Ok(if live {
        WikiLinkState::Resolved
    } else {
        WikiLinkState::Deleted
    })
}

async fn transition_target(
    db: &mut DbConn,
    prefix: &TablePrefix,
    target: u64,
    state: WikiLinkState,
) -> sqlx::Result<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_wikilinks");
    query(AssertSqlSafe(format!(
        "UPDATE {table} SET state=?,updated_at=CURRENT_TIMESTAMP
         WHERE resolved_entity_id=? AND resolved_entity_type='page' AND state<>?"
    )))
    .bind(state.as_str())
    .bind(target)
    .bind(state.as_str())
    .execute(db)
    .await?;
    Ok(())
}

async fn save_resolution(
    db: &mut DbConn,
    table: &str,
    id: u64,
    target: Option<u64>,
    state: WikiLinkState,
) -> sqlx::Result<()> {
    query(AssertSqlSafe(format!(
        "UPDATE {table} SET resolved_entity_id=?,resolved_entity_type=?,state=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
    ))).bind(target).bind(target.map(|_| "page")).bind(state.as_str()).bind(id).execute(db).await?;
    Ok(())
}

async fn resolve(
    db: &mut DbConn,
    prefix: &TablePrefix,
    source_book: Option<u64>,
    qualifier: Option<&str>,
    name: &str,
) -> sqlx::Result<(Option<u64>, WikiLinkState)> {
    let entities = prefix.quoted_table(db.kind(), "entities");
    let pages = prefix.quoted_table(db.kind(), "entity_page_data");
    let exact = |expression| db.kind().exact_text(expression);
    let mut q = QueryBuilder::new(format!(
        "SELECT e.id,e.book_id FROM {entities} e JOIN {pages} p ON p.page_id=e.id
         JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
         WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND {}=",
        exact("e.name")
    ));
    q.push_bind(name);
    if let Some(book) = qualifier {
        q.push(format!(" AND ({}=", exact("b.slug")))
            .push_bind(book)
            .push(format!(" OR {}=", exact("b.name")))
            .push_bind(book)
            .push(")");
    } else if let Some(book) = source_book {
        // Sorting by book affinity lets two rows distinguish a unique local
        // match, a unique global match, and all ambiguous cases.
        q.push(" ORDER BY CASE WHEN e.book_id=")
            .push_bind(book)
            .push(" THEN 0 ELSE 1 END");
    }
    q.push(" LIMIT 2");
    let candidates: Vec<(u64, u64)> = q.build_query_as().fetch_all(db).await?;
    Ok(match candidates.as_slice() {
        [] => (None, WikiLinkState::Unresolved),
        [(only, _)] => (Some(*only), WikiLinkState::Resolved),
        [(local, a), (_, b)] if qualifier.is_none() && source_book == Some(*a) && a != b => {
            (Some(*local), WikiLinkState::Resolved)
        }
        _ => (None, WikiLinkState::Ambiguous),
    })
}

enum PendingScope<'a> {
    Name(&'a str),
    Qualified,
}

async fn refresh_pending(db: &mut DbConn, prefix: &TablePrefix, scope: PendingScope<'_>) -> DomainResult<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_wikilinks");
    let entities = prefix.quoted_table(db.kind(), "entities");
    let pages = prefix.quoted_table(db.kind(), "entity_page_data");
    let mut cursor = 0u64;
    loop {
        let mut q = QueryBuilder::new(format!(
            "SELECT w.id,w.target_book_slug,w.target_page_name,e.book_id,w.state
             FROM {table} w JOIN {entities} e ON e.id=w.from_page_id AND e.type='page'
             JOIN {pages} p ON p.page_id=e.id AND p.draft=FALSE
             WHERE w.state IN ('unresolved','ambiguous') AND e.deleted_at IS NULL AND w.id>"
        ));
        q.push_bind(cursor);
        match scope {
            PendingScope::Name(name) => {
                q.push(" AND w.target_page_name=").push_bind(name);
            }
            PendingScope::Qualified => {
                q.push(" AND w.target_book_slug IS NOT NULL");
            }
        }
        q.push(" ORDER BY w.id LIMIT 100");
        type Pending = (u64, Option<String>, String, Option<u64>, String);
        let pending: Vec<Pending> = q.build_query_as().fetch_all(&mut *db).await?;
        let count = pending.len();
        for (id, qualifier, name, book, previous) in pending {
            let (target, state) = resolve(db, prefix, book, qualifier.as_deref(), &name).await?;
            if state.as_str() != previous {
                save_resolution(db, &table, id, target, state).await?;
            }
            cursor = id;
        }
        if count < 100 {
            break;
        }
    }
    Ok(())
}

type VisibleResolutions = HashMap<String, VecDeque<(WikiLinkState, Option<crate::models::Entity>)>>;

impl crate::repository::Repository {
    /// Projects the wiki index for a visible page. Hidden resolutions become
    /// unresolved entries without target metadata. Repeated occurrences
    /// retain their individually indexed resolution in source order.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let links = repo.visible_wikilinks(viewer, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_wikilinks(
        &self,
        viewer: &crate::auth::UserContext,
        source: u64,
    ) -> DomainResult<VisibleResolutions> {
        let mut tx = self.begin_domain().await?;
        if self
            .graph_entity_on(&mut tx, viewer, EntityKey::new(source, EntityType::Page))
            .await?
            .is_none()
        {
            return Ok(HashMap::new());
        }
        let wiki = self.table("oxshelf_wikilinks");
        let entries: Vec<(String, String, Option<u64>)> = query_as(AssertSqlSafe(format!(
            "SELECT raw_target,state,resolved_entity_id FROM {wiki} WHERE from_page_id=? ORDER BY id"
        )))
        .bind(source)
        .fetch_all(&mut *tx)
        .await?;
        let mut q = QueryBuilder::new("SELECT e.*");
        self.graph_visible_from(&mut q, viewer);
        q.push(format!(
            " AND e.type='page' AND EXISTS (SELECT 1 FROM {wiki} w
            WHERE w.from_page_id="
        ))
        .push_bind(source)
        .push(" AND w.state='resolved' AND w.resolved_entity_type=e.type AND w.resolved_entity_id=e.id)");
        let visible: Vec<crate::models::Entity> = q.build_query_as().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let visible: HashMap<_, _> = visible
            .into_iter()
            .map(|entity| (entity.key.id, entity))
            .collect();
        let mut projected = VisibleResolutions::new();
        for (raw, state, target) in entries {
            let entity = if state == "resolved" {
                target.and_then(|id| visible.get(&id).cloned())
            } else {
                None
            };
            let state = match state.as_str() {
                "ambiguous" => WikiLinkState::Ambiguous,
                "deleted" => WikiLinkState::Deleted,
                _ if entity.is_some() => WikiLinkState::Resolved,
                _ => WikiLinkState::Unresolved,
            };
            projected.entry(raw).or_default().push_back((state, entity));
        }
        Ok(projected)
    }
}
