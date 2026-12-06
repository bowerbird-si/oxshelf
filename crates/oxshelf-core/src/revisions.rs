//! Draft page workflow, autosaves, and published page revisions.

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    entities::validate_name,
    models::{Entity, EntityKey, EntityType, Page},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    repository::Repository,
    settings::SettingsRepo,
};
use sqlx::{AssertSqlSafe, MySql, MySqlConnection, QueryBuilder};
use time::OffsetDateTime;

/// Inputs to a page edit. Omitted fields keep their current values.
///
/// HTML for Markdown pages is supplied by the editor/renderer and is purified just like WYSIWYG HTML.
#[derive(Default)]
pub struct PageInput<'a> {
    /// New title, if supplied.
    pub name: Option<&'a str>,
    /// Rendered HTML.
    pub html: Option<&'a str>,
    /// Markdown source, when applicable.
    pub markdown: Option<&'a str>,
    /// Optional changelog message.
    pub summary: Option<&'a str>,
    /// Editor identifier, when changed.
    pub editor: Option<&'a str>,
    /// Template flag, changeable by template managers.
    pub template: Option<bool>,
}

/// A historical version or a user's own unpublished edit.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Revision {
    /// Revision storage ID.
    pub id: u32,
    /// Parent page ID.
    pub page_id: u64,
    /// Title at the time of the snapshot.
    pub name: String,
    /// HTML at the time of the snapshot.
    pub html: String,
    /// Plain text at the time of the snapshot.
    pub text: String,
    /// Author of the snapshot, if still available.
    pub created_by: Option<u32>,
    /// Original snapshot time.
    pub created_at: Option<OffsetDateTime>,
    /// Most recent autosave time.
    pub updated_at: Option<OffsetDateTime>,
    /// Page slug at snapshot time.
    pub slug: String,
    /// Book slug at snapshot time.
    pub book_slug: String,
    /// Snapshot type, either version or update_draft.
    #[sqlx(rename = "type")]
    pub kind: String,
    /// Markdown at snapshot time.
    pub markdown: String,
    /// Changelog message, if present.
    pub summary: Option<String>,
    /// Monotonic published revision counter.
    pub revision_number: i32,
}

/// Outcome of saving a page draft.
pub enum SavedDraft {
    /// New unpublished page, updated in place.
    Page(Page),
    /// Edit of a published page, stored separately.
    Update(Revision),
}

fn key(id: u64) -> EntityKey {
    EntityKey::new(id, EntityType::Page)
}

impl Repository {
    /// Creates an unpublished, actor-owned page and copies the first visible default template.
    pub async fn create_draft_page(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<Page> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let parent = self.lock_parent(&mut tx, book, chapter).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &parent, Permission::View).await?;
        access.require(&mut tx, &parent, Permission::PageCreate).await?;
        let container = self.prefix.table("entity_container_data");
        let entities = self.prefix.table("entities");
        let pages = self.prefix.table("entity_page_data");

        let mut template = None;
        for parent in [
            Some(parent.key),
            chapter.map(|_| EntityKey::new(book, EntityType::Book)),
        ]
        .into_iter()
        .flatten()
        {
            let id: Option<u64> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT default_template_id FROM {container} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(parent.id)
            .bind(parent.kind.as_str())
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            let Some(id) = id else {
                continue;
            };
            let mut query = QueryBuilder::<MySql>::new(format!(
                "SELECT p.html,p.markdown FROM {entities} e JOIN {pages} p ON p.page_id=e.id WHERE e.type="
            ));
            query
                .push_bind("page")
                .push(" AND e.id=")
                .push_bind(id)
                .push(" AND e.deleted_at IS NULL AND p.draft=")
                .push_bind(false)
                .push(" AND p.template=")
                .push_bind(true);
            access.restrict_entity_sql(&mut query);
            template = query
                .build_query_as::<(String, String)>()
                .fetch_optional(&mut *tx)
                .await?;
            if template.is_some() {
                break;
            }
        }

        let editor = SettingsRepo(self).get_on(&mut tx, "app-editor").await?;
        let id = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {entities} (type,name,slug,book_id,chapter_id,created_by,updated_by,owned_by,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,NOW(),NOW())"
        ))).bind("page").bind("New Page").bind("").bind(book).bind(chapter).bind(actor.id()).bind(actor.id()).bind(actor.id())
            .execute(&mut *tx).await?.last_insert_id();
        let (html, markdown) = template.unwrap_or_default();
        let (text, html) = self.content.prepare(&html)?;
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {pages} (page_id,draft,template,revision_count,editor,html,text,markdown) VALUES (?,?,?,?,?,?,?,?)")))
            .bind(id).bind(true).bind(false).bind(0u32).bind(editor.as_str().unwrap_or("wysiwyg")).bind(html).bind(text).bind(markdown)
            .execute(&mut *tx).await?;
        JointPermissionBuilder(self)
            .rebuild(&mut tx, Some(key(id)), None)
            .await?;
        let draft = self.page_on(&mut tx, id).await?;
        tx.commit().await?;
        Ok(draft)
    }

    /// Saves an own draft in place or upserts an actor-specific autosave on a published page.
    pub async fn save_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
    ) -> DomainResult<SavedDraft> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let mut page = self
            .editable_page(&mut tx, actor, page_id, Permission::Update)
            .await?;
        self.apply_page_input(actor, &mut page, input)?;
        let saved = if page.draft {
            self.write_page(&mut tx, actor, &page).await?;
            SavedDraft::Page(self.page_on(&mut tx, page_id).await?)
        } else {
            let table = self.prefix.table("page_revisions");
            let id: Option<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {table} WHERE page_id=? AND created_by=? AND type=? ORDER BY id DESC LIMIT 1"
            )))
            .bind(page_id)
            .bind(actor.id())
            .bind("update_draft")
            .fetch_optional(&mut *tx)
            .await?;
            let id = if let Some(id) = id {
                sqlx::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET name=?,html=?,text=?,markdown=?,updated_at=NOW() WHERE id=?"
                )))
                .bind(&page.entity.name)
                .bind(&page.html)
                .bind(&page.text)
                .bind(&page.markdown)
                .bind(id)
                .execute(&mut *tx)
                .await?;
                id
            } else {
                self.insert_revision(&mut tx, actor.id(), &page, "update_draft", None)
                    .await?
            };
            SavedDraft::Update(self.revision_on(&mut tx, page_id, id, "update_draft").await?)
        };
        tx.commit().await?;
        Ok(saved)
    }

    /// Publishes an own draft, writing version one and rebuilding grants in the same transaction.
    pub async fn publish_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let mut page = self
            .editable_page(&mut tx, actor, page_id, Permission::View)
            .await?;
        if !page.draft {
            return Err(DomainError::Invalid("page is already published"));
        }
        let book = page.entity.book_id.ok_or(DomainError::NotFound)?;
        let chapter = page.entity.chapter_id.filter(|id| *id != 0);
        let parent = self.lock_parent(&mut tx, book, chapter).await?;
        PermissionApplicator::new(self, actor)
            .require(&mut tx, &parent, Permission::PageCreate)
            .await?;
        let name = input.name.unwrap_or(&page.entity.name).to_owned();
        self.rename(&mut tx, &mut page.entity, &name).await?;
        self.apply_page_input(actor, &mut page, input)?;
        page.entity.priority = Some(self.next_priority(&mut tx, book, chapter).await?);
        page.draft = false;
        page.revision_count = 1;
        self.write_page(&mut tx, actor, &page).await?;
        JointPermissionBuilder(self)
            .rebuild(&mut tx, Some(key(page_id)), None)
            .await?;
        let summary = input
            .summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Initial publish");
        self.insert_revision(&mut tx, actor.id(), &page, "version", Some(summary))
            .await?;
        self.record_activity(&mut tx, actor.id(), "page_create", key(page_id), "")
            .await?;
        let page = self.page_on(&mut tx, page_id).await?;
        tx.commit().await?;
        Ok(page)
    }

    /// Updates a published page, creating a version snapshot when content or changelog changes.
    pub async fn update_page(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let page = self
            .editable_page(&mut tx, actor, page_id, Permission::Update)
            .await?;
        let page = self.update_version(&mut tx, actor, page, input, false).await?;
        tx.commit().await?;
        Ok(page)
    }

    async fn update_version(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        mut page: Page,
        input: &PageInput<'_>,
        restore: bool,
    ) -> DomainResult<Page> {
        if page.draft {
            return Err(DomainError::Invalid("page is not published"));
        }
        let id = page.entity.key.id;
        let old = (&page.entity.name, &page.html, &page.markdown);
        let summary = input.summary.map(str::trim).unwrap_or_default();
        let changed = restore
            || !summary.is_empty()
            || input.name.is_some_and(|s| s.trim() != old.0)
            || input.html.is_some_and(|s| s != old.1)
            || input.markdown.is_some_and(|s| s != old.2);
        if let Some(name) = input.name {
            self.rename(db, &mut page.entity, name).await?;
        }
        self.apply_page_input(actor, &mut page, input)?;
        page.revision_count = page
            .revision_count
            .checked_add(1)
            .ok_or(DomainError::Invalid("revision limit exceeded"))?;
        self.write_page(db, actor, &page).await?;
        self.clear_update_draft(db, actor.id(), id).await?;
        if changed {
            self.insert_revision(db, actor.id(), &page, "version", Some(summary))
                .await?;
            self.prune_revisions(db, id).await?;
        }
        let event = if restore { "page_restore" } else { "page_update" };
        self.record_activity(db, actor.id(), event, key(id), "").await?;
        self.page_on(db, id).await
    }

    fn apply_page_input(
        &self,
        actor: &UserContext,
        page: &mut Page,
        input: &PageInput<'_>,
    ) -> DomainResult<()> {
        if let Some(name) = input.name {
            validate_name(name)?;
            page.entity.name = name.trim().into();
        }
        if let Some(html) = input.html {
            (page.text, page.html) = self.content.prepare(html)?;
            if input.markdown.is_none() {
                page.markdown.clear();
            }
        }
        if let Some(md) = input.markdown {
            if input.html.is_none() {
                let mut options = comrak::Options::default();
                options.extension.table = true;
                options.extension.strikethrough = true;
                options.extension.tasklist = true;
                let rendered = comrak::markdown_to_html(md, &options);
                (page.text, page.html) = self.content.prepare(&rendered)?;
            }
            page.markdown = md.into();
        }
        if let Some(editor) = input.editor.filter(|_| actor.has(Permission::EditorChange)) {
            if !matches!(
                editor,
                "markdown" | "wysiwyg" | "wysiwyg-tinymce" | "wysiwyg-lexical"
            ) {
                return Err(DomainError::Invalid("unknown page editor"));
            }
            page.editor = editor.into();
        }
        if let Some(template) = input.template.filter(|_| actor.has(Permission::TemplatesManage)) {
            page.template = template;
        }
        Ok(())
    }

    /// Loads a page without applying visibility, inside an already-authorized transaction.
    pub(crate) async fn page_on(&self, db: &mut MySqlConnection, id: u64) -> DomainResult<Page> {
        let entities = self.prefix.table("entities");
        let pages = self.prefix.table("entity_page_data");
        sqlx::query_as(AssertSqlSafe(format!("SELECT e.*,p.* FROM {entities} e JOIN {pages} p ON p.page_id=e.id WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL")))
            .bind(id).bind("page").fetch_optional(db).await?.ok_or(DomainError::NotFound)
    }

    pub(crate) async fn require_draft_owner(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        entity: &Entity,
    ) -> DomainResult<()> {
        let pages = self.prefix.table("entity_page_data");
        let draft: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT draft FROM {pages} WHERE page_id=?"
        )))
        .bind(entity.key.id)
        .fetch_one(db)
        .await?;
        if draft && (entity.owned_by != Some(actor.id()) || entity.created_by != Some(actor.id())) {
            return Err(DomainError::NotFound);
        }
        Ok(())
    }

    async fn editable_page(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        id: u64,
        action: Permission,
    ) -> DomainResult<Page> {
        let row = self.lock_entity(db, key(id)).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(db, &row, Permission::View).await?;
        self.require_draft_owner(db, actor, &row).await?;
        if action != Permission::View {
            access.require(db, &row, action).await?;
        }
        self.page_on(db, id).await
    }

    async fn write_page(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        page: &Page,
    ) -> DomainResult<()> {
        let entities = self.prefix.table("entities");
        let pages = self.prefix.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {entities} SET name=?,slug=?,priority=?,updated_by=?,updated_at=NOW() WHERE id=? AND type=?")))
            .bind(&page.entity.name).bind(&page.entity.slug).bind(page.entity.priority).bind(actor.id()).bind(page.entity.key.id).bind("page")
            .execute(&mut *db).await?;
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET draft=?,template=?,revision_count=?,editor=?,html=?,text=?,markdown=? WHERE page_id=?")))
            .bind(page.draft).bind(page.template).bind(page.revision_count).bind(&page.editor).bind(&page.html).bind(&page.text).bind(&page.markdown).bind(page.entity.key.id)
            .execute(db).await?;
        Ok(())
    }

    async fn insert_revision(
        &self,
        db: &mut MySqlConnection,
        actor: u32,
        page: &Page,
        kind: &'static str,
        summary: Option<&str>,
    ) -> DomainResult<u32> {
        let table = self.prefix.table("page_revisions");
        let book = self
            .book_slug(db, page.entity.book_id)
            .await?
            .ok_or(DomainError::NotFound)?;
        let number = if kind == "version" {
            i32::try_from(page.revision_count).map_err(|_| DomainError::Invalid("revision limit exceeded"))?
        } else {
            0
        };
        let summary = summary.map(|s| s.chars().take(191).collect::<String>());
        let id = sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (page_id,name,html,text,created_by,created_at,updated_at,slug,book_slug,type,markdown,summary,revision_number) VALUES (?,?,?,?,?,NOW(),NOW(),?,?,?,?,?,?)")))
            .bind(page.entity.key.id).bind(&page.entity.name).bind(&page.html).bind(&page.text).bind(actor).bind(&page.entity.slug).bind(book)
            .bind(kind).bind(&page.markdown).bind(summary).bind(number).execute(db).await?.last_insert_id();
        u32::try_from(id).map_err(|_| DomainError::Invalid("revision ID exceeds storage range"))
    }

    async fn revision_on(
        &self,
        db: &mut MySqlConnection,
        page: u64,
        revision: u32,
        kind: &str,
    ) -> DomainResult<Revision> {
        let table = self.prefix.table("page_revisions");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE page_id=? AND id=? AND type=?"
        )))
        .bind(page)
        .bind(revision)
        .bind(kind)
        .fetch_optional(db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn prune_revisions(&self, db: &mut MySqlConnection, page: u64) -> DomainResult<()> {
        let Some(limit) = self.content.revision_limit else {
            return Ok(());
        };
        let table = self.prefix.table("page_revisions");
        let keep_from: Option<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE page_id=? AND type=? ORDER BY id DESC LIMIT ? OFFSET ?"
        )))
        .bind(page)
        .bind("version")
        .bind(1u32)
        .bind(limit.max(1) - 1)
        .fetch_optional(&mut *db)
        .await?;
        if let Some(keep_from) = keep_from {
            sqlx::query(AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE page_id=? AND type=? AND id<?"
            )))
            .bind(page)
            .bind("version")
            .bind(keep_from)
            .execute(db)
            .await?;
        }
        Ok(())
    }

    /// Lists historical published versions of a visible page.
    pub async fn list_revisions(&self, actor: &UserContext, page: u64) -> DomainResult<Vec<Revision>> {
        actor.require(Permission::RevisionViewAll)?;
        let mut query = self.visible_revisions(actor, page);
        query.push(" ORDER BY r.revision_number DESC,r.id DESC");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Reads one published revision for a visible page.
    pub async fn get_revision(
        &self,
        actor: &UserContext,
        page: u64,
        revision: u32,
    ) -> DomainResult<Option<Revision>> {
        actor.require(Permission::RevisionViewAll)?;
        let mut query = self.visible_revisions(actor, page);
        query.push(" AND r.id=").push_bind(revision);
        Ok(query.build_query_as().fetch_optional(&self.pool).await?)
    }

    fn visible_revisions(&self, actor: &UserContext, page: u64) -> QueryBuilder<MySql> {
        let table = self.prefix.table("page_revisions");
        let mut query = QueryBuilder::<MySql>::new(format!("SELECT r.* FROM {table} r WHERE r.page_id="));
        query.push_bind(page).push(" AND r.type=").push_bind("version");
        PermissionApplicator::new(self, actor).restrict_page_relation_sql(&mut query);
        query
    }

    /// Restores a published version as a new snapshot without rewinding the revision counter.
    pub async fn restore_revision(
        &self,
        actor: &UserContext,
        page: u64,
        revision: u32,
    ) -> DomainResult<Page> {
        actor.require(Permission::RevisionViewAll)?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let current = self
            .editable_page(&mut tx, actor, page, Permission::Update)
            .await?;
        let old = self.revision_on(&mut tx, page, revision, "version").await?;
        let summary = format!(
            "Restored from revision {revision} ({})",
            old.summary.as_deref().unwrap_or_default()
        );
        let input = PageInput {
            name: Some(&old.name),
            html: Some(&old.html),
            markdown: Some(&old.markdown),
            summary: Some(&summary),
            ..Default::default()
        };
        let out = self.update_version(&mut tx, actor, current, &input, true).await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Removes an old published snapshot. The current snapshot is protected.
    pub async fn delete_revision(&self, actor: &UserContext, page: u64, revision: u32) -> DomainResult<()> {
        actor.require(Permission::RevisionViewAll)?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        self.editable_page(&mut tx, actor, page, Permission::Delete)
            .await?;
        let table = self.prefix.table("page_revisions");
        let latest: Option<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE page_id=? AND type=? ORDER BY revision_number DESC,id DESC LIMIT 1"
        )))
        .bind(page)
        .bind("version")
        .fetch_optional(&mut *tx)
        .await?;
        if latest == Some(revision) {
            return Err(DomainError::Invalid("cannot delete the current revision"));
        }
        let result = sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE id=? AND page_id=? AND type=?"
        )))
        .bind(revision)
        .bind(page)
        .bind("version")
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() == 0 {
            return Err(DomainError::NotFound);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Removes the actor's autosave for a visible page.
    pub async fn destroy_user_draft(&self, actor: &UserContext, page: u64) -> DomainResult<()> {
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        self.editable_page(&mut tx, actor, page, Permission::View).await?;
        self.clear_update_draft(&mut tx, actor.id(), page).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn clear_update_draft(&self, db: &mut MySqlConnection, actor: u32, page: u64) -> sqlx::Result<()> {
        let table = self.prefix.table("page_revisions");
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE page_id=? AND created_by=? AND type=?"
        )))
        .bind(page)
        .bind(actor)
        .bind("update_draft")
        .execute(db)
        .await?;
        Ok(())
    }
}
