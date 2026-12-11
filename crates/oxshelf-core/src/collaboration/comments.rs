use super::{require_member, visible_on};
use crate::db::DbConn;
use crate::db::QueryBuilder;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::{EntityKey, EntityType},
    permissions::Permission,
    repository::Repository,
    settings::{SettingsRepo, truthy},
};
use laravel_rust_purifier::{Purifier, PurifierConfig, PurifierError};
use serde_json::json;
use sqlx::AssertSqlSafe;
use std::{cell::RefCell, collections::HashSet, sync::OnceLock};
use time::OffsetDateTime;

/// An HTML mention extractor. Only anchor attributes in the purified comment are used.
///
/// ```
/// use oxshelf_core::collaboration::MentionParser;
/// let ids = MentionParser::user_ids(r#"<a data-mention-user-id="2">@Sam</a>"#)?;
/// assert_eq!(ids, [2]);
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub struct MentionParser;

impl MentionParser {
    /// Returns positive, unique account IDs in document order.
    pub fn user_ids(html: &str) -> DomainResult<Vec<u32>> {
        Ok(Self::from_clean(&sanitize(html)?))
    }

    fn from_clean(html: &str) -> Vec<u32> {
        use html5ever::tokenizer::{
            BufferQueue, StartTag, TagToken, Token, TokenSink, TokenSinkResult, Tokenizer,
        };
        #[derive(Default)]
        struct Sink(RefCell<Vec<u32>>);
        impl TokenSink for Sink {
            type Handle = ();

            fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
                if let TagToken(tag) = token
                    && tag.kind == StartTag
                    && &*tag.name == "a"
                    && let Some(attr) = tag
                        .attrs
                        .iter()
                        .find(|a| &*a.name.local == "data-mention-user-id")
                    && let Ok(id) = attr.value.trim().parse::<u32>()
                    && id > 0
                {
                    self.0.borrow_mut().push(id);
                }
                TokenSinkResult::Continue
            }
        }
        let tokenizer = Tokenizer::new(Sink::default(), Default::default());
        let buffer = BufferQueue::default();
        buffer.push_back(html.into());
        let _ = tokenizer.feed(&buffer);
        tokenizer.end();
        let mut ids = tokenizer.sink.0.into_inner();
        let mut seen = HashSet::new();
        ids.retain(|id| seen.insert(*id));
        ids
    }
}

fn sanitize(html: &str) -> DomainResult<String> {
    static PURIFIER: OnceLock<Result<Purifier, PurifierError>> = OnceLock::new();
    let purifier = PURIFIER.get_or_init(|| {
        Purifier::new(Some(PurifierConfig::from_settings(Some(&json!({
            "settings": {
                "default": {"HTML.Allowed": "a[href|title|target|data-mention-user-id],br,code,em,li,ol,p,span,strong,ul"},
                "custom_attributes": [["a", "data-mention-user-id", "Integer"]]
            }
        })))?))
    }).as_ref().map_err(Clone::clone)?;
    Ok(purifier.clean(html, None)?)
}

fn content_ref(value: &str) -> &str {
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if value.chars().count() <= 191
        && !value.chars().any(char::is_control)
        && let Some(value_body) = value.strip_prefix("bkmrk-")
        && let Some((head, range)) = value_body.rsplit_once(':')
        && let Some((_, occurrence)) = head.rsplit_once(':')
        && !occurrence.is_empty()
        && digits(occurrence)
        && (range.is_empty() || range.split_once('-').is_some_and(|(a, b)| digits(a) && digits(b)))
    {
        return value;
    }
    ""
}

/// A comment and its public author information. Stored HTML is purified on read.
#[derive(Debug, sqlx::FromRow)]
pub struct Comment {
    /// Global ID, used for mutations.
    pub id: u32,
    /// ID of the page this comment belongs to.
    pub commentable_id: u64,
    /// Comment ID within the page.
    pub local_id: u32,
    /// Parent's local ID, if any.
    pub parent_id: Option<u32>,
    /// Sanitized body.
    pub safe_html: String,
    /// Inline selection reference, or empty.
    pub content_ref: String,
    /// Whether a top-level thread is archived.
    pub archived: bool,
    /// Author's account ID if known.
    pub author_id: Option<u32>,
    /// Last editor user ID.
    pub updated_by: Option<u32>,
    /// Public author name if the account still exists.
    pub author_name: Option<String>,
    /// Profile slug when the author's account still exists.
    pub author_slug: Option<String>,
    /// Creation time.
    pub created_at: Option<OffsetDateTime>,
    /// Last modification time.
    pub updated_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Comment {
    id,
    commentable_id,
    local_id,
    parent_id,
    safe_html,
    content_ref,
    archived,
    author_id,
    updated_by,
    author_name,
    author_slug,
    created_at,
    updated_at,
});

/// Mutations on a single existing comment.
pub enum CommentChange<'a> {
    /// Replace the HTML body.
    Edit(&'a str),
    /// Change the archive state of a root thread.
    Archive(bool),
    /// Atomically edit and/or set archive state using the REST update permission.
    ApiUpdate {
        /// Replacement HTML.
        html: Option<&'a str>,
        /// New archive state.
        archived: Option<bool>,
    },
    /// Remove the comment without deleting its replies.
    Delete,
    /// Delete through the REST API, retaining the original reply relationships.
    ApiDelete,
}

/// Permission-checked storage for published-page discussions.
pub struct CommentRepo<'a>(&'a Repository);

impl<'a> CommentRepo<'a> {
    /// Binds comment storage to the repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Creates a comment, allocating the next local ID under the shared domain lock.
    pub async fn create(
        &self,
        actor: &UserContext,
        page: u64,
        html: &str,
        parent: Option<i64>,
        reference: &str,
    ) -> DomainResult<Comment> {
        self.create_inner(actor, page, (html, parent, reference), false)
            .await
    }

    /// Creates a REST comment irrespective of the page UI's discussion setting.
    ///
    /// For example, pass `Some(1)` as the parent to reply to local comment ID 1.
    pub async fn api_create(
        &self,
        actor: &UserContext,
        page: u64,
        html: &str,
        parent: Option<i64>,
        reference: &str,
    ) -> DomainResult<Comment> {
        self.create_inner(actor, page, (html, parent, reference), true)
            .await
    }

    async fn create_inner(
        &self,
        actor: &UserContext,
        page: u64,
        (html, parent, reference): (&str, Option<i64>, &str),
        api: bool,
    ) -> DomainResult<Comment> {
        let repo = self.0;
        let mut tx = repo.begin_domain_transaction().await?;
        let actor = &repo.user_context_on(tx.conn(), actor.id()).await?;
        require_member(actor)?;
        let row = visible_on(repo, tx.conn(), actor, EntityKey::new(page, EntityType::Page)).await?;
        actor.require(Permission::CommentCreateAll)?;
        if repo.page_on(tx.conn(), page).await?.draft {
            return Err(DomainError::Invalid("Cannot add a comment to a draft page"));
        }
        self.require_published_on(tx.conn(), actor, page).await?;
        if !api {
            self.require_enabled(tx.conn()).await?;
        }
        let html = comment_body(html)?;
        let table = repo.table("comments");
        // Both the allocator and the parent lookup see committed rows after the domain lock.
        let (max, parent_exists): (Option<u32>, i64) = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT MAX(local_id),COUNT(CASE WHEN local_id=? THEN 1 END) FROM {table} WHERE commentable_type='page' AND commentable_id=?"
        )))
        .bind(parent).bind(page).fetch_one(tx.conn()).await?;
        let local = max
            .unwrap_or_default()
            .checked_add(1)
            .ok_or(DomainError::Invalid("comment limit reached"))?;
        let id = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (commentable_type,commentable_id,html,parent_id,local_id,created_by,updated_by,content_ref,archived,created_at,updated_at) VALUES ('page',?,?,?,?,?,?,?,FALSE,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(page).bind(&html).bind(parent.filter(|_| parent_exists != 0)).bind(local)
        .bind(actor.id()).bind(actor.id()).bind(content_ref(reference)).insert_id(tx.conn()).await?;
        let mentions = self.mentions(tx.conn(), actor, id, &html).await?;
        let comment = self.read_on(tx.conn(), id).await?;
        let detail = comment_descriptor(&comment);
        let mut activity = repo
            .record_activity_on(tx.conn(), actor.id(), "comment_create", (id, "comment"), &detail)
            .await?;
        let commented_on = repo
            .record_activity(tx.conn(), actor.id(), "commented_on", row.key, "")
            .await?;
        activity.related_item = Some(comment_projection(&comment));
        activity.new_mentions = mentions;
        activity.comment_id = Some(comment.id);
        tx.commit_with_activities([&activity, &commented_on]).await?;
        Ok(comment)
    }

    /// Changes a visible comment and returns the post-mutation comment or thread.
    ///
    /// Editing returns just the changed comment. Archive returns the page's full comment set so
    /// the caller can render the root thread, and delete returns an empty list.
    pub async fn change(
        &self,
        actor: &UserContext,
        id: u32,
        change: CommentChange<'_>,
    ) -> DomainResult<Vec<Comment>> {
        self.change_inner(actor, id, change, None).await
    }

    /// Changes a discussion comment on the specified page without loading its thread.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::collaboration::CommentRepo<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::collaboration::CommentChange;
    /// repo.change_for_page(actor, 7, 42, CommentChange::Archive(true)).await
    /// # }
    /// ```
    pub async fn change_for_page(
        &self,
        actor: &UserContext,
        page: u64,
        id: u32,
        change: CommentChange<'_>,
    ) -> DomainResult<()> {
        self.change_inner(actor, id, change, Some(page)).await?;
        Ok(())
    }

    async fn change_inner(
        &self,
        actor: &UserContext,
        id: u32,
        change: CommentChange<'_>,
        expected_page: Option<u64>,
    ) -> DomainResult<Vec<Comment>> {
        let repo = self.0;
        let mut tx = repo.begin_domain_transaction().await?;
        let actor = &repo.user_context_on(tx.conn(), actor.id()).await?;
        require_member(actor)?;
        let table = repo.table("comments");
        let (page, local, parent, author): (u64, u32, Option<u32>, Option<u32>) =
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT commentable_id,local_id,parent_id,created_by FROM {table} WHERE id=? AND commentable_type='page'"
            )))
            .bind(id).fetch_optional(tx.conn()).await?.ok_or(DomainError::NotFound)?;
        if expected_page.is_some_and(|expected| page != expected) {
            return Err(DomainError::NotFound);
        }
        self.require_published_on(tx.conn(), actor, page).await?;
        if !matches!(change, CommentChange::ApiUpdate { .. } | CommentChange::ApiDelete) {
            self.require_enabled(tx.conn()).await?;
        }
        let update = owns_or_all(
            actor,
            author,
            Permission::CommentUpdateOwn,
            Permission::CommentUpdateAll,
        );
        let delete = owns_or_all(
            actor,
            author,
            Permission::CommentDeleteOwn,
            Permission::CommentDeleteAll,
        );
        let mut mentions = Vec::new();
        let before = self.read_on(tx.conn(), u64::from(id)).await?;
        let result = match change {
            CommentChange::Edit(body) if update => {
                let html = comment_body(body)?;
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET html=?,updated_by=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                )))
                .bind(&html)
                .bind(actor.id())
                .bind(id)
                .execute(tx.conn())
                .await?;
                mentions = self.mentions(tx.conn(), actor, u64::from(id), &html).await?;
                vec![self.read_on(tx.conn(), u64::from(id)).await?]
            }
            CommentChange::Archive(archived) if update || delete => {
                if parent.is_some() {
                    return Err(DomainError::Invalid(
                        "Only top-level comments can be archived or unarchived",
                    ));
                }
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET archived=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                )))
                .bind(archived)
                .bind(id)
                .execute(tx.conn())
                .await?;
                if expected_page.is_some() {
                    vec![self.read_on(tx.conn(), u64::from(id)).await?]
                } else {
                    self.list_on(tx.conn(), page).await?
                }
            }
            CommentChange::ApiUpdate { html, archived } if update => {
                if let (Some(_), Some(archived)) = (parent, archived) {
                    return Err(DomainError::Invalid(if archived {
                        "Only top-level comments can be archived."
                    } else {
                        "Only top-level comments can be un-archived."
                    }));
                }
                let html = html.map(comment_body).transpose()?;
                if html.is_some() || archived.is_some() {
                    crate::db::query(AssertSqlSafe(format!(
                        "UPDATE {table} SET html=COALESCE(?,html),archived=COALESCE(?,archived),updated_by=COALESCE(?,updated_by),updated_at=CURRENT_TIMESTAMP WHERE id=?"
                    )))
                    .bind(html.as_deref()).bind(archived).bind(html.as_ref().map(|_|actor.id())).bind(id)
                    .execute(tx.conn()).await?;
                }
                if let Some(html) = html {
                    mentions = self.mentions(tx.conn(), actor, u64::from(id), &html).await?;
                }
                vec![self.read_on(tx.conn(), u64::from(id)).await?]
            }
            CommentChange::Delete | CommentChange::ApiDelete if delete => {
                if matches!(change, CommentChange::Delete) {
                    // Preserve the UI's existing cleanup of missing parent references.
                    crate::db::query(AssertSqlSafe(format!("UPDATE {table} SET parent_id=NULL WHERE commentable_type='page' AND commentable_id=? AND parent_id=?")))
                        .bind(page).bind(local).execute(tx.conn()).await?;
                }
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
                    .bind(id)
                    .execute(tx.conn())
                    .await?;
                let history = repo.table("mention_history");
                crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {history} WHERE mentionable_type='comment' AND mentionable_id=?"
                )))
                .bind(id)
                .execute(tx.conn())
                .await?;
                Vec::new()
            }
            _ => return Err(DomainError::Forbidden),
        };
        let event = if matches!(change, CommentChange::Delete | CommentChange::ApiDelete) {
            "comment_delete"
        } else {
            "comment_update"
        };
        let current = result.iter().find(|comment| comment.id == id).unwrap_or(&before);
        let detail = comment_descriptor(current);
        let mut activity = repo
            .record_activity_on(tx.conn(), actor.id(), event, (u64::from(id), "comment"), &detail)
            .await?;
        activity.related_item = Some(comment_projection(current));
        activity.new_mentions = mentions;
        activity.comment_id = Some(id);
        tx.commit_with_activities([&activity]).await?;
        Ok(result)
    }

    /// Loads the comments for a visible, published page when discussions are enabled.
    pub async fn list(&self, actor: &UserContext, page: u64) -> DomainResult<Option<Vec<Comment>>> {
        let mut tx = self.0.begin_domain().await?;
        self.require_published_on(&mut tx, actor, page).await?;
        let enabled = self.enabled(&mut tx).await?;
        let comments = if enabled {
            Some(self.list_on(&mut tx, page).await?)
        } else {
            None
        };
        tx.commit().await?;
        Ok(comments)
    }

    /// Lists a bounded page of published comments for a page the actor can view.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let comments = oxshelf_core::collaboration::CommentRepo::new(repo);
    /// let first = comments.list_page(actor, 1, 25, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_page(
        &self,
        actor: &UserContext,
        page: u64,
        limit: u32,
        offset: u64,
    ) -> DomainResult<Vec<Comment>> {
        let mut tx = self.0.begin_domain().await?;
        self.require_published_on(&mut tx, actor, page).await?;
        let mut query = QueryBuilder::new(self.select("c.commentable_id="));
        query.push_bind(page);
        query
            .push(" ORDER BY c.local_id,c.id LIMIT ")
            .push_bind(limit.min(51))
            .push(" OFFSET ")
            .push_bind(offset);
        let mut rows: Vec<Comment> = query.build_query_as().fetch_all(&mut *tx).await?;
        for row in &mut rows {
            row.safe_html = sanitize(&row.safe_html)?;
        }
        tx.commit().await?;
        Ok(rows)
    }

    /// Finds one comment in an enabled, visible discussion.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::collaboration::CommentRepo<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let comment = repo.get_for_page(actor, 7, 42).await?;
    /// assert_eq!(comment.commentable_id, 7);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_for_page(&self, actor: &UserContext, page: u64, id: u32) -> DomainResult<Comment> {
        let mut db = self.0.pool.begin_snapshot().await?;
        self.require_published_on(&mut db, actor, page).await?;
        self.require_enabled(&mut db).await?;
        let mut row: Comment =
            crate::db::query_as(AssertSqlSafe(self.select("c.commentable_id=? AND c.id=?")))
                .bind(page)
                .bind(id)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(DomainError::NotFound)?;
        row.safe_html = sanitize(&row.safe_html)?;
        db.commit().await?;
        Ok(row)
    }

    /// Returns at most 20 roots (active or archived), or immediate replies to
    /// one parent local ID. Returns a lookahead flag for paging.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::collaboration::CommentRepo<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (roots, more) = repo.discussion_page(actor, 7, None, false, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn discussion_page(
        &self,
        actor: &UserContext,
        page: u64,
        parent: Option<u32>,
        archived: bool,
        offset: u64,
    ) -> DomainResult<(Vec<(Comment, bool)>, bool)> {
        const LIMIT: usize = 20;
        let mut db = self.0.pool.begin_snapshot().await?;
        self.require_published_on(&mut db, actor, page).await?;
        self.require_enabled(&mut db).await?;
        let table = self.0.table("comments");
        // Imported or REST-deleted parents may be absent. Keep their replies
        // reachable at root level. The same relation powers the reply buttons.
        let mut query = QueryBuilder::new(self.select("c.commentable_id="));
        query.push_bind(page);
        if let Some(parent) = parent {
            query.push(" AND c.parent_id=").push_bind(parent);
        } else {
            query.push(format!(
                " AND (c.parent_id IS NULL OR NOT EXISTS (SELECT 1 FROM {table} parent                  WHERE parent.commentable_type='page' AND parent.commentable_id=c.commentable_id                  AND parent.local_id=c.parent_id)) AND c.archived="
            )).push_bind(archived);
        }
        query
            .push(" ORDER BY c.local_id,c.id LIMIT 21 OFFSET ")
            .push_bind(offset);
        let mut rows: Vec<Comment> = query.build_query_as().fetch_all(&mut *db).await?;
        let more = rows.len() > LIMIT;
        rows.truncate(LIMIT);
        let mut with_replies = HashSet::new();
        if !rows.is_empty() {
            let mut query = QueryBuilder::new(format!(
                "SELECT DISTINCT parent_id FROM {table} WHERE commentable_type='page' AND commentable_id="
            ));
            query.push_bind(page).push(" AND parent_id IN (");
            let mut values = query.separated(", ");
            for row in &rows {
                values.push_bind(row.local_id);
            }
            values.push_unseparated(")");
            with_replies.extend(query.build_query_scalar::<u32>().fetch_all(&mut *db).await?);
        }
        let mut result = Vec::with_capacity(rows.len());
        for mut row in rows {
            row.safe_html = sanitize(&row.safe_html)?;
            let has_replies = with_replies.contains(&row.local_id);
            result.push((row, has_replies));
        }
        db.commit().await?;
        Ok((result, more))
    }

    /// Loads a visible published comment and optionally its immediate replies.
    pub async fn api_read(
        &self,
        actor: &UserContext,
        id: u32,
        replies: bool,
    ) -> DomainResult<(Comment, Vec<Comment>)> {
        let mut tx = self.0.begin_domain().await?;
        let table = self.0.table("comments");
        let page: u64 = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT commentable_id FROM {table} WHERE id=? AND commentable_type='page'"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DomainError::NotFound)?;
        self.require_published_on(&mut tx, actor, page).await?;
        let row = self.read_on(&mut tx, u64::from(id)).await?;
        let mut children = if replies {
            crate::db::query_as::<Comment>(AssertSqlSafe(
                self.select("c.commentable_id=? AND c.parent_id=? ORDER BY c.id"),
            ))
            .bind(page)
            .bind(row.local_id)
            .fetch_all(&mut *tx)
            .await?
        } else {
            Vec::new()
        };
        for child in &mut children {
            child.safe_html = sanitize(&child.safe_html)?;
        }
        tx.commit().await?;
        Ok((row, children))
    }

    async fn require_published_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
    ) -> DomainResult<()> {
        if !self.0.published_page_visible_on(db, actor, page).await? {
            return Err(DomainError::NotFound);
        }
        Ok(())
    }

    async fn enabled(&self, db: &mut DbConn) -> DomainResult<bool> {
        Ok(!truthy(
            &SettingsRepo::new(self.0)
                .get_on(db, "app-disable-comments")
                .await?,
        ))
    }

    async fn require_enabled(&self, db: &mut DbConn) -> DomainResult<()> {
        if self.enabled(db).await? {
            Ok(())
        } else {
            Err(DomainError::Forbidden)
        }
    }

    fn select(&self, filter: &'static str) -> String {
        let comments = self.0.table("comments");
        let users = self.0.table("users");
        format!(
            "SELECT c.id,c.commentable_id,COALESCE(c.html,'') AS safe_html,c.parent_id,c.local_id,c.content_ref,c.archived,c.created_by AS author_id,c.updated_by,u.name AS author_name,u.slug AS author_slug,c.created_at,c.updated_at FROM {comments} c LEFT JOIN {users} u ON c.created_by=u.id WHERE c.commentable_type='page' AND {filter}"
        )
    }

    async fn read_on(&self, db: &mut DbConn, id: u64) -> DomainResult<Comment> {
        let mut row: Comment = crate::db::query_as(AssertSqlSafe(self.select("c.id=?")))
            .bind(id)
            .fetch_one(&mut *db)
            .await?;
        row.safe_html = sanitize(&row.safe_html)?;
        Ok(row)
    }

    async fn list_on(&self, db: &mut DbConn, page: u64) -> DomainResult<Vec<Comment>> {
        let mut rows: Vec<Comment> = crate::db::query_as(AssertSqlSafe(
            self.select("c.commentable_id=? ORDER BY c.local_id,c.id"),
        ))
        .bind(page)
        .fetch_all(&mut *db)
        .await?;
        for row in &mut rows {
            row.safe_html = sanitize(&row.safe_html)?;
        }
        Ok(rows)
    }

    async fn mentions(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        html: &str,
    ) -> DomainResult<Vec<u32>> {
        let history = self.0.table("mention_history");
        let candidates = MentionParser::from_clean(html);
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let previous: HashSet<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT to_user_id FROM {history} WHERE mentionable_type='comment' AND mentionable_id=?"
        )))
        .bind(id)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .collect();
        let users = self.0.table("users");
        let mut added = Vec::new();
        for recipient in candidates {
            if recipient == actor.id() || previous.contains(&recipient) {
                continue;
            }
            let exists: bool = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT 1 FROM {users} WHERE id=?)"
            )))
            .bind(recipient)
            .fetch_one(&mut *db)
            .await?;
            if !exists {
                continue;
            }
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {history} (mentionable_type,mentionable_id,from_user_id,to_user_id,created_at,updated_at) VALUES ('comment',?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(id).bind(actor.id()).bind(recipient).execute(&mut *db).await?;
            added.push(recipient);
        }
        Ok(added)
    }
}

fn comment_descriptor(comment: &Comment) -> String {
    format!(
        "Comment #{} (ID: {}) for page (ID: {})",
        comment.local_id, comment.id, comment.commentable_id
    )
}

fn comment_projection(comment: &Comment) -> serde_json::Value {
    json!({
        "id": comment.id, "commentable_type": "page", "commentable_id": comment.commentable_id,
        "local_id": comment.local_id, "parent_id": comment.parent_id,
        "content_ref": comment.content_ref, "archived": comment.archived,
        "created_by": comment.author_id, "updated_by": comment.updated_by,
        "created_at": crate::webhooks::stamp(comment.created_at), "updated_at": crate::webhooks::stamp(comment.updated_at)
    })
}

fn owns_or_all(actor: &UserContext, owner: Option<u32>, own: Permission, all: Permission) -> bool {
    actor.has(all) || (owner == Some(actor.id()) && actor.has(own))
}

fn comment_body(input: &str) -> DomainResult<String> {
    if input.trim().is_empty() {
        return Err(DomainError::Invalid("Comment HTML is required"));
    }
    sanitize(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_are_unique_anchors_in_safe_html() -> DomainResult<()> {
        let html = r#"<script><a data-mention-user-id="100"></a></script><span data-mention-user-id="3">X</span>
            <a data-mention-user-id="0">0</a><a data-mention-user-id="-1">-1</a>
            <a data-mention-user-id="5" href="javascript:alert(1)" onclick="alert(1)">Five</a>
            <a data-mention-user-id="5">Five</a><a data-mention-user-id="7">Seven</a>"#;
        let safe = sanitize(html)?;
        assert!(!safe.contains("alert"));
        assert!(!safe.contains("<script"));
        assert_eq!(MentionParser::user_ids(html)?, [5, 7]);
        Ok(())
    }

    #[test]
    fn references_use_bookmark_occurrence_and_optional_range() {
        for good in ["bkmrk-x:0:", "bkmrk-a:10:2-5", "bkmrk-a:1:-"] {
            assert_eq!(content_ref(good), good);
        }
        for bad in ["missing:0:", "bkmrk-x:x:", "bkmrk-x:1:2", "bkmrk-a\n:1:"] {
            assert_eq!(content_ref(bad), "");
        }
    }
}
