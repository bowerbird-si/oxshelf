//! Draft page workflow, autosaves, and published page revisions.

use crate::doc::PageDocPublished;

use crate::activity::ActivityEvent;
use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    entities::{ContentOptions, validate_name},
    hooks::EntityEvent,
    models::{Entity, EntityKey, EntityType, Page},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    repository::Repository,
    settings::SettingsRepo,
};
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
#[path = "doc/storage.rs"]
pub(crate) mod block_doc;

/// Inputs to a page edit. Omitted fields keep their current values.
///
/// Non-empty Markdown takes precedence over HTML. Rendered HTML is always purified.
#[derive(Clone, Default)]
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
    /// Replacement tags when supplied, including an explicit empty list.
    pub tags: Option<Vec<crate::collaboration::Tag>>,
    /// Rejects an update if another writer has changed the revision count.
    pub expected_revision_count: Option<u32>,
}

/// Selects an editor for content supplied by an API request or portable import.
///
/// ```
/// use oxshelf_core::revisions::content_editor;
/// assert_eq!(content_editor(Some("# Notes"), None), Some("markdown"));
/// ```
pub fn content_editor(markdown: Option<&str>, html: Option<&str>) -> Option<&'static str> {
    if markdown.is_some_and(|value| !value.is_empty()) {
        Some("markdown")
    } else if html.is_some_and(|value| !value.is_empty()) {
        Some("wysiwyg")
    } else {
        None
    }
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
crate::db::row_projection!(Revision {
    id,
    page_id,
    name,
    html,
    text,
    created_by,
    created_at,
    updated_at,
    slug,
    book_slug,
    kind => (rename = "type"),
    markdown,
    summary,
    revision_number,
});

/// Outcome of saving a page draft.
pub enum SavedDraft {
    /// New unpublished page, updated in place.
    Page(Page),
    /// Edit of a published page, stored separately.
    Update(Revision),
}

/// A published revision listing row without its historical content.
///
/// ```
/// # fn label(row: &oxshelf_core::revisions::RevisionMeta) -> &str {
/// &row.name
/// # }
/// ```
#[derive(sqlx::FromRow)]
pub struct RevisionMeta {
    /// Revision ID.
    pub id: u32,
    /// Historical page title.
    pub name: String,
    /// Author ID, if known.
    pub created_by: Option<u32>,
    /// Time of the revision.
    pub created_at: Option<OffsetDateTime>,
    /// Optional changelog.
    pub summary: Option<String>,
    /// Sequential revision number.
    pub revision_number: i32,
    /// Whether the historical content was authored as Markdown.
    pub is_markdown: bool,
}
crate::db::row_projection!(RevisionMeta {
    id,
    name,
    created_by,
    created_at,
    summary,
    revision_number,
    is_markdown,
});

fn check_revision_count(expected: Option<u32>, page: &Page) -> DomainResult<()> {
    let actual = page.revision_count;
    if let Some(expected) = expected.filter(|&expected| expected != actual) {
        return Err(DomainError::RevisionConflict {
            expected,
            actual,
            updated_at: page.entity.updated_at,
        });
    }
    Ok(())
}

fn key(id: u64) -> EntityKey {
    EntityKey::new(id, EntityType::Page)
}

fn prepare_page_content(
    options: ContentOptions,
    html: &str,
    markdown: &str,
) -> DomainResult<(String, String)> {
    if markdown.is_empty() {
        return options.prepare(html);
    }
    // Markdown intentionally accepts literal HTML, so the resulting HTML must
    // use the wiki policy even if filtering of submitted editor HTML is disabled.
    ContentOptions {
        filtering: true,
        ..options
    }
    .prepare(&crate::markdown::render_markdown(markdown)?)
}

impl Repository {
    /// Creates an unpublished, actor-owned page and copies the first visible default template.
    pub async fn create_draft_page(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<Page> {
        self.create_draft_page_with_input(actor, book, chapter, &PageInput::default())
            .await
    }

    /// Creates an unpublished, actor-owned page and saves its initial edits atomically.
    ///
    /// ```no_run
    /// # async fn save(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::revisions::PageInput;
    /// let input = PageInput { name: Some("Draft notes"), ..Default::default() };
    /// repo.create_draft_page_with_input(actor, 1, None, &input).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_draft_page_with_input(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        self.create_initial_draft(actor, (book, chapter), input, None)
            .await
    }

    /// Creates a sub-page draft or publishes it immediately, atomically with its parentage.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let page = repo.create_sub_page(actor, (1, None), 7, &Default::default(), false).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_sub_page(
        &self,
        actor: &UserContext,
        container: (u64, Option<u64>),
        parent: u64,
        input: &PageInput<'_>,
        draft: bool,
    ) -> DomainResult<Page> {
        if draft {
            self.create_initial_draft(actor, container, input, Some(parent))
                .await
        } else {
            self.create_initial_published(actor, container, input, None, Some(parent))
                .await
        }
    }

    async fn create_initial_draft(
        &self,
        actor: &UserContext,
        (book, chapter): (u64, Option<u64>),
        input: &PageInput<'_>,
        parent: Option<u64>,
    ) -> DomainResult<Page> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.begin_domain().await?;
        let id = self
            .insert_initial_page(&mut tx, actor, book, chapter, parent)
            .await?;
        if let Some(parent) = parent {
            self.reparent_page_on(&mut tx, id, Some(parent)).await?;
        }
        let mut draft = self.page_on(&mut tx, id).await?;
        let has_canonical_template = self.canonical_doc_on(&mut tx, &draft).await?.is_some();
        let body_supplied = input.html.is_some() || input.markdown.is_some();
        if has_canonical_template
            && (!body_supplied
                || matches_stored_projection(
                    &draft.html,
                    &draft.markdown,
                    input,
                    self.content,
                    self.app_base_url.as_ref(),
                ))
        {
            let meta_only = PageInput {
                html: None,
                markdown: None,
                ..input.clone()
            };
            self.apply_page_input(actor, &mut draft, &meta_only)?;
            self.write_page(&mut tx, actor, &draft).await?;
        } else {
            self.apply_page_input(actor, &mut draft, input)?;
            self.write_page(&mut tx, actor, &draft).await?;
            if has_canonical_template && body_supplied {
                block_doc::invalidate_page_doc(&mut tx, &self.prefix, id).await?;
            }
        }
        JointPermissionBuilder(self)
            .rebuild(&mut tx, Some(key(id)), None)
            .await?;
        let draft = self.page_on(&mut tx, id).await?;
        self.emit_entity_event(&mut tx, EntityEvent::Created(key(id)))
            .await?;
        self.save_entity_tags(&mut tx, key(id), input.tags.as_deref())
            .await?;
        tx.commit().await?;
        Ok(draft)
    }

    /// Creates and publishes a guest page atomically, without committing a
    /// shared draft. The caller must first resolve a valid public web context.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, book: u64) -> oxshelf_core::DomainResult<()> {
    /// let guest = repo.public_user().await?;
    /// repo.create_guest_page(&guest, book, None, &Default::default()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_guest_page(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        if !actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        self.create_page(actor, book, chapter, input).await
    }

    /// Publishes a new page without committing an intermediate draft.
    ///
    /// ```no_run
    /// # async fn create(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let page = repo.create_page(actor, 1, None, &Default::default()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_page(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        self.create_page_with_priority(actor, book, chapter, input, None)
            .await
    }

    pub(crate) async fn create_page_with_priority(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
        input: &PageInput<'_>,
        priority: Option<u32>,
    ) -> DomainResult<Page> {
        self.create_initial_published(actor, (book, chapter), input, priority, None)
            .await
    }

    async fn create_initial_published(
        &self,
        actor: &UserContext,
        (book, chapter): (u64, Option<u64>),
        input: &PageInput<'_>,
        priority: Option<u32>,
        parent: Option<u64>,
    ) -> DomainResult<Page> {
        let mut tx = self.begin_domain().await?;
        let id = self
            .insert_initial_page(&mut tx, actor, book, chapter, parent)
            .await?;
        if let Some(parent) = parent {
            self.reparent_page_on(&mut tx, id, Some(parent)).await?;
        }
        let initial = self.page_on(&mut tx, id).await?;
        let (page, activity) = self.publish_on(&mut tx, actor, initial, input, priority).await?;
        self.emit_entity_event(&mut tx, EntityEvent::Created(key(id)))
            .await?;
        self.save_entity_tags(&mut tx, key(id), input.tags.as_deref())
            .await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
            .await?;
        let page = self.page_on(&mut tx, id).await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(page)
    }

    async fn insert_initial_page(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
        page_parent: Option<u64>,
    ) -> DomainResult<u64> {
        let parent = self.lock_parent(db, book, chapter).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(db, &parent, Permission::View).await?;
        access.require(db, &parent, Permission::PageCreate).await?;
        if let Some(id) = page_parent {
            self.validate_sub_page_parent_on(db, actor, book, chapter, id)
                .await?;
        }
        self.require_mirror_destination(db, book, parent.key).await?;
        let (html, markdown, canonical) = self
            .page_template_with_doc_on(db, actor, parent.key, book, chapter)
            .await?;
        let id = self
            .insert_page_draft_on(db, actor, (book, chapter), (&html, &markdown))
            .await?;
        if let Some(doc) = canonical.as_ref() {
            let mut page = self.page_on(db, id).await?;
            page.html = crate::doc::render_html(doc)?;
            page.markdown = crate::doc::render_markdown(doc)?;
            page.text = crate::doc::render_plain_text(doc);
            self.write_page(db, actor, &page).await?;
            self.write_canonical_doc(db, &page, doc).await?;
        }
        Ok(id)
    }

    // Imports stage a blank draft under the authorization already checked by the
    // runner. A destination's default template is not part of the archive.
    pub(crate) async fn insert_page_draft_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        (book, chapter): (u64, Option<u64>),
        (html, markdown): (&str, &str),
    ) -> DomainResult<u64> {
        let pages = self.table("entity_page_data");

        let editor = if self.mirror_write {
            serde_json::Value::String("wysiwyg".into())
        } else {
            SettingsRepo(self).get_on(db, "app-editor").await?
        };
        let id = self
            .entity_insert(
                db,
                "type,name,slug,book_id,chapter_id,created_by,updated_by,owned_by,created_at,updated_at",
                "?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP",
            )
            .await?
            .bind("page")
            .bind("New Page")
            .bind("")
            .bind(book)
            .bind(chapter)
            .bind(actor.id())
            .bind(actor.id())
            .bind(actor.id())
            .insert_id(&mut *db)
            .await?;

        let (text, html) = prepare_page_content(self.content, html, markdown)?;
        crate::db::query(AssertSqlSafe(format!("INSERT INTO {pages} (page_id,draft,template,revision_count,editor,html,text,markdown) VALUES (?,?,?,?,?,?,?,?)")))
            .bind(id).bind(true).bind(false).bind(0u32).bind(editor.as_str().unwrap_or("wysiwyg")).bind(html).bind(text).bind(markdown)
            .execute(&mut *db).await?;
        Ok(id)
    }

    /// Reads the initial editor content of a visible, writable parent without creating a draft.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (html, markdown) = repo.page_template(actor, 1, None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn page_template(
        &self,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<(String, String)> {
        let book_row = self
            .visible_entity(actor, EntityKey::new(book, EntityType::Book))
            .await?
            .ok_or(DomainError::NotFound)?;
        let parent = if let Some(chapter) = chapter {
            self.visible_entity(actor, EntityKey::new(chapter, EntityType::Chapter))
                .await?
                .filter(|row| row.book_id == Some(book))
                .ok_or(DomainError::NotFound)?
        } else {
            book_row
        };
        let mut db = self.pool.acquire().await?;
        PermissionApplicator::new(self, actor)
            .require(&mut db, &parent, Permission::PageCreate)
            .await?;
        let (html, markdown) = self
            .page_template_on(&mut db, actor, parent.key, book, chapter)
            .await?;
        let (_, html) = prepare_page_content(self.content, &html, &markdown)?;
        Ok((html, markdown))
    }

    async fn page_template_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        parent: EntityKey,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<(String, String)> {
        let (html, markdown, _) = self
            .page_template_with_doc_on(db, actor, parent, book, chapter)
            .await?;
        Ok((html, markdown))
    }

    async fn page_template_with_doc_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        parent: EntityKey,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<(String, String, Option<crate::doc::Doc>)> {
        let access = PermissionApplicator::new(self, actor);
        let container = self.table("entity_container_data");
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");

        for parent in [
            Some(parent),
            chapter.map(|_| EntityKey::new(book, EntityType::Book)),
        ]
        .into_iter()
        .flatten()
        {
            let id: Option<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT default_template_id FROM {container} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(parent.id)
            .bind(parent.kind.as_str())
            .fetch_optional(&mut *db)
            .await?
            .flatten();
            let Some(id) = id else {
                continue;
            };
            let mut query = QueryBuilder::new(format!(
                "SELECT e.id,p.html,p.markdown FROM {entities} e JOIN {pages} p ON p.page_id=e.id WHERE e.type="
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
            if let Some((template_id, html, markdown)) = query
                .build_query_as::<(u64, String, String)>()
                .fetch_optional(&mut *db)
                .await?
            {
                let canonical =
                    block_doc::load_canonical_doc_on_prefix(db, &self.prefix, template_id, &html, &markdown)
                        .await?;
                return Ok((html, markdown, canonical));
            }
        }

        Ok((String::new(), String::new(), None))
    }

    /// Saves an own draft in place or upserts an actor-specific autosave on a published page.
    ///
    /// Refuses an unversioned overwrite when a generation-managed v2 private draft already exists;
    /// use [`Repository::save_draft_checked`] when supplying an observed generation token.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let saved = repo.save_draft(actor, 7, &Default::default()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn save_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
    ) -> DomainResult<SavedDraft> {
        self.save_draft_checked(actor, page_id, input, None).await
    }

    /// Saves a legacy draft while honoring an optional caller-observed draft generation.
    ///
    /// When `expected_draft_generation` is `Some(gen)`, the save fails with
    /// [`DomainError::DraftGenerationConflict`] if the actor's draft generation moved.
    /// When `None`, the save refuses to replace an active v2-managed draft.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let saved = repo.save_draft_checked(actor, 7, &Default::default(), Some(3)).await?;
    /// let _ = saved;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn save_draft_checked(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        expected_draft_generation: Option<u64>,
    ) -> DomainResult<SavedDraft> {
        self.save_draft_with_generation(actor, page_id, input, None, expected_draft_generation, false)
            .await
            .map(|(saved, _)| saved)
    }

    /// Saves a title-only edit on an existing HTML-backed private draft while
    /// preserving its private HTML verbatim.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.save_doc_draft_title(actor, 7, "Renamed", 1, 2).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn save_doc_draft_title(
        &self,
        actor: &UserContext,
        page_id: u64,
        name: &str,
        expected_revision_count: u32,
        generation: u64,
    ) -> DomainResult<u64> {
        validate_name(name)?;
        let title = name.trim();
        let mut tx = self.begin_domain().await?;
        let (actor, page, private) = self
            .checked_doc_editor_on(&mut tx, actor, page_id, Some(expected_revision_count), generation)
            .await?;
        let html_backed_page = private.is_none()
            && self.canonical_doc_on(&mut tx, &page).await?.is_none()
            && page.markdown.is_empty()
            && !page.html.is_empty();
        if page.draft {
            let parent = self
                .lock_parent(
                    &mut tx,
                    page.entity.book_id.ok_or(DomainError::NotFound)?,
                    page.entity.chapter_id.filter(|id| *id != 0),
                )
                .await?;
            PermissionApplicator::new(self, &actor)
                .require(&mut tx, &parent, Permission::PageCreate)
                .await?;
        }
        if let Some(draft) = private.as_ref().filter(|draft| draft.is_html_backed()) {
            let revs = self.table("page_revisions");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {revs} SET name=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
            )))
            .bind(title)
            .bind(draft.revision_id())
            .execute(&mut *tx)
            .await?;
            let saved_generation = self
                .record_draft_metadata_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    draft,
                    draft.base_revision().or(Some(page.revision_count)),
                    draft.is_known_stale(),
                    true,
                )
                .await?;
            tx.commit().await?;
            return Ok(saved_generation);
        }
        if !html_backed_page {
            return Err(DomainError::Invalid("an HTML-backed draft or page is required"));
        }
        let mut draft_page = page.clone();
        draft_page.entity.name = title.into();
        let rev_id = self
            .insert_revision(&mut tx, actor.id(), &draft_page, "update_draft", None)
            .await?;
        let (saved_generation, _) = self
            .record_legacy_draft_generation(
                &mut tx,
                &page,
                (actor.id(), rev_id),
                (Some(page.revision_count), false),
                ("", None),
                None,
                true,
            )
            .await?;
        tx.commit().await?;
        Ok(saved_generation)
    }

    /// Publishes an existing HTML-backed draft or page verbatim with atomic
    /// revision and draft-generation preconditions.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::revisions::PageInput;
    /// let input = PageInput { name: Some("Renamed"), expected_revision_count: Some(1), ..Default::default() };
    /// repo.publish_html_doc_draft(actor, 7, &input, 2).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish_html_doc_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        generation: u64,
    ) -> DomainResult<PageDocPublished> {
        let revision = input
            .expected_revision_count
            .ok_or(DomainError::Invalid("expected revision count is required"))?;
        let mut tx = self.begin_domain().await?;
        let (actor, page, private) = self
            .checked_doc_editor_on(&mut tx, actor, page_id, Some(revision), generation)
            .await?;
        let html_backed_page = private.is_none()
            && self.canonical_doc_on(&mut tx, &page).await?.is_none()
            && page.markdown.is_empty()
            && !page.html.is_empty();
        let (source_title, source_html, source_text, current_gen) =
            if let Some(draft) = private.as_ref().filter(|draft| draft.is_html_backed()) {
                (
                    draft.title().to_owned(),
                    draft.html().to_owned(),
                    draft.text().to_owned(),
                    draft.generation(),
                )
            } else if html_backed_page {
                (page.entity.name.clone(), page.html.clone(), page.text.clone(), 0)
            } else {
                return Err(DomainError::Invalid("an HTML-backed draft or page is required"));
            };
        Self::require_doc_template_change(&actor, &page, input.template)?;
        Self::validate_doc_tags(input.tags.as_deref())?;
        let previous = page.entity.clone();
        // Do not re-run HTML purification on an untouched HTML body during a
        // title-only publish; copy the stored HTML and plain text verbatim.
        let publish_input = PageInput {
            name: input.name.or(Some(source_title.as_str())),
            summary: input.summary,
            template: input.template,
            tags: input.tags.clone(),
            ..Default::default()
        };
        if page.draft {
            let mut page = page;
            page.html = source_html;
            page.text = source_text;
            page.markdown.clear();
            let book = page.entity.book_id.ok_or(DomainError::NotFound)?;
            let chapter = page.entity.chapter_id.filter(|id| *id != 0);
            let parent = self.lock_parent(&mut tx, book, chapter).await?;
            PermissionApplicator::new(self, &actor)
                .require(&mut tx, &parent, Permission::PageCreate)
                .await?;
            if let Some(parent_id) = self.page_parent_on(&mut tx, page_id).await? {
                self.validate_sub_page_parent_on(&mut tx, &actor, book, chapter, parent_id)
                    .await?;
            }
            let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
            let actor_high_water = self
                .actor_draft_generation_on(&mut tx, page_id, actor.id())
                .await?;
            let draft_generation = self
                .advance_draft_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    high_water,
                    actor_high_water,
                    high_water.max(actor_high_water),
                )
                .await?;
            let (page, activity) = self
                .publish_on(&mut tx, &actor, page, &publish_input, None)
                .await?;
            self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                .await?;
            self.emit_entity_event(&mut tx, EntityEvent::Published(key(page_id)))
                .await?;
            crate::sorting::BookSorter::new(self)
                .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
                .await?;
            let page = self.page_on(&mut tx, page_id).await?;
            self.commit_with_activities(tx, [&activity]).await?;
            return Ok(PageDocPublished {
                page,
                draft_generation,
            });
        }
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let actor_high_water = self
            .actor_draft_generation_on(&mut tx, page_id, actor.id())
            .await?;
        let draft_generation = self
            .advance_draft_generation(
                &mut tx,
                page_id,
                actor.id(),
                high_water,
                actor_high_water,
                current_gen.max(actor_high_water),
            )
            .await?;
        let (page, activity) = self
            .update_version(
                &mut tx,
                &actor,
                page,
                &publish_input,
                VersionUpdate::Publish {
                    clear_draft: true,
                    record_metadata: true,
                },
                VersionSource::PreservedHtml {
                    html: &source_html,
                    text: &source_text,
                },
            )
            .await?;
        self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
            .await?;
        self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
            .await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
            .await?;
        let page = self.page_on(&mut tx, page_id).await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(PageDocPublished {
            page,
            draft_generation,
        })
    }

    /// Saves a Markdown autosave only if both editor preconditions still hold.
    ///
    /// When `confirm_conversion_loss` is `false`, a body-changing Markdown save
    /// refuses to overwrite a private block draft that contains a drawing scene.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::revisions::PageInput;
    /// let input = PageInput { markdown: Some("# Notes"), expected_revision_count: Some(1), ..Default::default() };
    /// repo.save_markdown_doc_draft(actor, 7, &input, 0, false).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn save_markdown_doc_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        generation: u64,
        confirm_conversion_loss: bool,
    ) -> DomainResult<u64> {
        self.save_draft_with_generation(
            actor,
            page_id,
            input,
            Some(generation),
            None,
            confirm_conversion_loss,
        )
        .await
        .map(|(_, generation)| generation)
    }

    async fn save_draft_with_generation(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        generation: Option<u64>,
        legacy_expected_generation: Option<u64>,
        confirm_conversion_loss: bool,
    ) -> DomainResult<(SavedDraft, u64)> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let preflight_base = if generation.is_some() {
            self.preflight_base_conversion_warnings(actor, page_id).await?
        } else {
            None
        };
        let mut tx = self.begin_domain().await?;
        let refreshed;
        let (actor, mut page) = if let Some(generation) = generation {
            let (current_actor, page) = self
                .checked_markdown_editor_on(
                    &mut tx,
                    actor,
                    page_id,
                    input.expected_revision_count,
                    generation,
                    input.editor,
                )
                .await?;
            refreshed = current_actor;
            (&refreshed, page)
        } else {
            let page = self
                .editable_page(&mut tx, actor, page_id, Permission::View)
                .await?;
            (actor, page)
        };
        let access = PermissionApplicator::new(self, actor);
        if page.draft {
            let parent = self
                .lock_parent(
                    &mut tx,
                    page.entity.book_id.ok_or(DomainError::NotFound)?,
                    page.entity.chapter_id.filter(|id| *id != 0),
                )
                .await?;
            access.require(&mut tx, &parent, Permission::PageCreate).await?;
        } else {
            access.require(&mut tx, &page.entity, Permission::Update).await?;
        }
        self.require_mirror_editable(&mut tx, key(page_id)).await?;
        let previous = page.entity.clone();
        let published_snapshot = page.clone();
        self.apply_page_input(actor, &mut page, input)?;
        let saved = if page.draft {
            let existing = self.private_doc_on(&mut tx, actor, &published_snapshot).await?;
            let body_supplied = input.html.is_some() || input.markdown.is_some();
            let markdown_supplied = input
                .markdown
                .is_some_and(|md| !md.is_empty() || input.html.is_none_or(str::is_empty));
            let preserves_scene_draft = existing.as_ref().is_some_and(|draft| {
                draft_preserves_scene(draft, input, self.content, self.app_base_url.as_ref())
            });
            if !confirm_conversion_loss
                && !preserves_scene_draft
                && body_supplied
                && let Some(draft) = existing.as_ref().filter(|draft| draft.has_block_only_scene())
            {
                let has_canonical = self
                    .canonical_doc_on(&mut tx, &published_snapshot)
                    .await?
                    .is_some();
                return Err(DomainError::ConversionLossConfirmationRequired(
                    scene_loss_warnings(draft, &published_snapshot, has_canonical, preflight_base.as_ref()),
                ));
            }
            if generation.is_none() {
                let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
                let actor_high_water = self
                    .actor_draft_generation_on(&mut tx, page_id, actor.id())
                    .await?;
                let current = high_water.max(actor_high_water);
                if let Some(expected) = legacy_expected_generation {
                    if expected != current {
                        return Err(DomainError::DraftGenerationConflict {
                            expected,
                            actual: current,
                        });
                    }
                } else if existing
                    .as_ref()
                    .is_some_and(block_doc::PrivateDoc::is_v2_managed)
                {
                    return Err(DomainError::DraftGenerationConflict {
                        expected: 0,
                        actual: current,
                    });
                }
            }
            if let Some(draft) = existing.as_ref().filter(|_| preserves_scene_draft) {
                let title = if input.name.is_some() {
                    page.entity.name.as_str()
                } else {
                    draft.title()
                };
                let metadata_changed =
                    page.editor != published_snapshot.editor || page.template != published_snapshot.template;
                if (generation.is_none() && input.name.is_some()) || metadata_changed {
                    let mut meta_page = published_snapshot.clone();
                    if generation.is_none() && input.name.is_some() {
                        meta_page.entity.name = page.entity.name.clone();
                    }
                    meta_page.editor = page.editor.clone();
                    meta_page.template = page.template;
                    self.write_page(&mut tx, actor, &meta_page).await?;
                }
                let revs = self.table("page_revisions");
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {revs} SET name=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                )))
                .bind(title)
                .bind(draft.revision_id())
                .execute(&mut *tx)
                .await?;
                self.record_draft_metadata_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    draft,
                    draft.base_revision(),
                    draft.is_known_stale(),
                    generation.is_some() || legacy_expected_generation.is_some() || draft.is_v2_managed(),
                )
                .await?;
                self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
                    .await?;
                self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                    .await?;
                if generation.is_some() {
                    SavedDraft::Update(
                        self.revision_on(&mut tx, page_id, draft.revision_id(), "update_draft")
                            .await?,
                    )
                } else {
                    SavedDraft::Page(self.page_on(&mut tx, page_id).await?)
                }
            } else if body_supplied {
                let had_canonical = self
                    .canonical_doc_on(&mut tx, &published_snapshot)
                    .await?
                    .is_some();
                let base_has_warnings = !had_canonical
                    && match preflight_base.as_ref() {
                        Some((html, md, cached))
                            if html == &published_snapshot.html && md == &published_snapshot.markdown =>
                        {
                            cached.is_some()
                        }
                        _ => !block_doc::legacy_warning_messages(
                            &published_snapshot.html,
                            &published_snapshot.markdown,
                        )
                        .is_empty(),
                    };
                let replaced_page_html = existing.is_none()
                    && !had_canonical
                    && markdown_supplied
                    && published_snapshot.markdown.is_empty()
                    && !published_snapshot.html.is_empty();
                let replaced_page_has_warnings = replaced_page_html && base_has_warnings;
                let store_in_revision = generation.is_some()
                    || legacy_expected_generation.is_some()
                    || replaced_page_has_warnings
                    || existing.as_ref().is_some_and(|d| {
                        d.is_v2_managed()
                            || d.has_block_only_scene()
                            || d.has_warnings()
                            || d.is_html_backed()
                            || (d.has_doc() && base_has_warnings)
                    });
                if store_in_revision {
                    // Keep the original unpublished page row's title and body intact
                    // so discarding this pending draft recovers the untouched base.
                    // Still persist explicit page-level metadata (editor, template, tags).
                    if page.editor != published_snapshot.editor
                        || page.template != published_snapshot.template
                    {
                        let mut meta_page = published_snapshot.clone();
                        meta_page.editor = page.editor.clone();
                        meta_page.template = page.template;
                        self.write_page(&mut tx, actor, &meta_page).await?;
                    }
                    if !page.markdown.is_empty() {
                        page.html.clear();
                    }
                    let rev_id = if let Some(draft) = existing.as_ref() {
                        let title = if input.name.is_some() {
                            page.entity.name.as_str()
                        } else {
                            draft.title()
                        };
                        let revs = self.table("page_revisions");
                        crate::db::query(AssertSqlSafe(format!(
                            "UPDATE {revs} SET name=?,html=?,text=?,markdown=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                        )))
                        .bind(title)
                        .bind(&page.html)
                        .bind(&page.text)
                        .bind(&page.markdown)
                        .bind(draft.revision_id())
                        .execute(&mut *tx)
                        .await?;
                        draft.revision_id()
                    } else {
                        self.insert_revision(&mut tx, actor.id(), &page, "update_draft", None)
                            .await?
                    };
                    let replaced_html = existing
                        .as_ref()
                        .filter(|draft| draft.is_html_backed() && markdown_supplied)
                        .map(|draft| draft.html())
                        .or_else(|| replaced_page_has_warnings.then_some(published_snapshot.html.as_str()));
                    let base = existing
                        .as_ref()
                        .map_or((Some(published_snapshot.revision_count), false), |draft| {
                            (draft.base_revision(), draft.is_known_stale())
                        });
                    let _ = self
                        .record_legacy_draft_generation(
                            &mut tx,
                            &published_snapshot,
                            (actor.id(), rev_id),
                            base,
                            (&page.markdown, replaced_html),
                            preflight_base.as_ref(),
                            generation.is_some()
                                || legacy_expected_generation.is_some()
                                || existing
                                    .as_ref()
                                    .is_some_and(block_doc::PrivateDoc::is_v2_managed),
                        )
                        .await?;
                    self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
                        .await?;
                    self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                        .await?;
                    SavedDraft::Update(self.revision_on(&mut tx, page_id, rev_id, "update_draft").await?)
                } else {
                    if input.name.is_none()
                        && let Some(draft) = existing.as_ref()
                    {
                        page.entity.name = draft.title().to_owned();
                    }
                    self.write_page(&mut tx, actor, &page).await?;
                    block_doc::invalidate_page_doc(&mut tx, &self.prefix, page_id).await?;
                    let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
                    let actor_high_water = self
                        .actor_draft_generation_on(&mut tx, page_id, actor.id())
                        .await?;
                    self.advance_draft_generation(
                        &mut tx,
                        page_id,
                        actor.id(),
                        high_water,
                        actor_high_water,
                        high_water,
                    )
                    .await?;
                    self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
                    let draft = self.page_on(&mut tx, page_id).await?;
                    self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
                        .await?;
                    self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                        .await?;
                    SavedDraft::Page(draft)
                }
            } else if generation.is_some() {
                // Keep the original unpublished page row's title and body intact for
                // bodyless v2 autosaves too so Discard always restores the untouched base.
                if page.editor != published_snapshot.editor || page.template != published_snapshot.template {
                    let mut meta_page = published_snapshot.clone();
                    meta_page.editor = page.editor.clone();
                    meta_page.template = page.template;
                    self.write_page(&mut tx, actor, &meta_page).await?;
                }
                let rev_id = if let Some(draft) = existing.as_ref() {
                    let title = if input.name.is_some() {
                        page.entity.name.as_str()
                    } else {
                        draft.title()
                    };
                    let revs = self.table("page_revisions");
                    crate::db::query(AssertSqlSafe(format!(
                        "UPDATE {revs} SET name=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                    )))
                    .bind(title)
                    .bind(draft.revision_id())
                    .execute(&mut *tx)
                    .await?;
                    self.record_draft_metadata_generation(
                        &mut tx,
                        page_id,
                        actor.id(),
                        draft,
                        draft.base_revision(),
                        draft.is_known_stale(),
                        true,
                    )
                    .await?;
                    draft.revision_id()
                } else {
                    let mut draft_page = published_snapshot.clone();
                    if input.name.is_some() {
                        draft_page.entity.name = page.entity.name.clone();
                    }
                    let id = self
                        .insert_revision(&mut tx, actor.id(), &draft_page, "update_draft", None)
                        .await?;
                    let _ = self
                        .record_legacy_draft_generation(
                            &mut tx,
                            &published_snapshot,
                            (actor.id(), id),
                            (Some(published_snapshot.revision_count), false),
                            (&draft_page.markdown, None),
                            preflight_base.as_ref(),
                            generation.is_some() || legacy_expected_generation.is_some(),
                        )
                        .await?;
                    id
                };
                self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
                    .await?;
                self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                    .await?;
                SavedDraft::Update(self.revision_on(&mut tx, page_id, rev_id, "update_draft").await?)
            } else {
                if input.name.is_none()
                    && let Some(draft) = existing.as_ref()
                {
                    page.entity.name = draft.title().to_owned();
                }
                self.write_page(&mut tx, actor, &page).await?;
                let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
                let actor_high_water = self
                    .actor_draft_generation_on(&mut tx, page_id, actor.id())
                    .await?;
                self.advance_draft_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    high_water,
                    actor_high_water,
                    high_water,
                )
                .await?;
                if input.name.is_some() {
                    let revs = self.table("page_revisions");
                    crate::db::query(AssertSqlSafe(format!(
                        "UPDATE {revs} SET name=?,updated_at=CURRENT_TIMESTAMP WHERE page_id=? AND created_by=? AND type='update_draft'"
                    )))
                    .bind(&page.entity.name)
                    .bind(page_id)
                    .bind(actor.id())
                    .execute(&mut *tx)
                    .await?;
                }
                let draft = self.page_on(&mut tx, page_id).await?;
                self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
                    .await?;
                self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                    .await?;
                SavedDraft::Page(draft)
            }
        } else {
            // BookStack stores the source of a Markdown autosave, without its
            // rendered HTML. The editor projection regenerates HTML when needed.
            if !page.markdown.is_empty() {
                page.html.clear();
            }
            let table = self.table("page_revisions");
            let id: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {table} WHERE page_id=? AND created_by=? AND type=? ORDER BY created_at{},id DESC LIMIT 1", self.kind().desc()
            )))
            .bind(page_id)
            .bind(actor.id())
            .bind("update_draft")
            .fetch_optional(&mut *tx)
            .await?;
            let existing = if let Some(id) = id {
                self.private_doc_by_id_on(&mut tx, id).await?
            } else {
                None
            };
            let (base_revision, known_stale) = match existing.as_ref() {
                Some(draft) => {
                    let latest = self.latest_version_on(&mut tx, page_id).await?;
                    if let Some(base) = draft.base_revision() {
                        (Some(base), draft.is_known_stale())
                    } else if draft.is_stale(&page, latest) {
                        // Pre-Wave-3 sidecarless draft whose base revision is unknown:
                        // preserve None rather than inventing a base revision while
                        // keeping known staleness across the delayed save.
                        (None, true)
                    } else {
                        (Some(page.revision_count), false)
                    }
                }
                None => (Some(page.revision_count), false),
            };
            let body_supplied = input.html.is_some() || input.markdown.is_some();
            let markdown_supplied = input
                .markdown
                .is_some_and(|md| !md.is_empty() || input.html.is_none_or(str::is_empty));
            let preserves_scene_draft = existing.as_ref().is_some_and(|draft| {
                draft_preserves_scene(draft, input, self.content, self.app_base_url.as_ref())
            });
            if !confirm_conversion_loss
                && body_supplied
                && !preserves_scene_draft
                && let Some(draft) = existing.as_ref().filter(|draft| draft.has_block_only_scene())
            {
                let has_canonical = self
                    .canonical_doc_on(&mut tx, &published_snapshot)
                    .await?
                    .is_some();
                return Err(DomainError::ConversionLossConfirmationRequired(
                    scene_loss_warnings(draft, &published_snapshot, has_canonical, preflight_base.as_ref()),
                ));
            }
            if generation.is_none() {
                let actor_high_water = self
                    .actor_draft_generation_on(&mut tx, page_id, actor.id())
                    .await?;
                let current = existing
                    .as_ref()
                    .map_or(actor_high_water, |d| d.generation().max(actor_high_water));
                if let Some(expected) = legacy_expected_generation {
                    if expected != current {
                        return Err(DomainError::DraftGenerationConflict {
                            expected,
                            actual: current,
                        });
                    }
                } else if existing
                    .as_ref()
                    .is_some_and(block_doc::PrivateDoc::is_v2_managed)
                {
                    return Err(DomainError::DraftGenerationConflict {
                        expected: 0,
                        actual: current,
                    });
                }
            }
            let id = if let (Some(id), Some(draft)) = (id, existing.as_ref())
                && (!body_supplied || preserves_scene_draft)
            {
                let title = if input.name.is_some() {
                    page.entity.name.as_str()
                } else {
                    draft.title()
                };
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET name=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                )))
                .bind(title)
                .bind(id)
                .execute(&mut *tx)
                .await?;
                self.record_draft_metadata_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    draft,
                    base_revision,
                    known_stale,
                    generation.is_some() || legacy_expected_generation.is_some() || draft.is_v2_managed(),
                )
                .await?;
                id
            } else {
                let id = if let Some(id) = id {
                    let title = if input.name.is_some() {
                        page.entity.name.as_str()
                    } else {
                        existing
                            .as_ref()
                            .map_or(page.entity.name.as_str(), |draft| draft.title())
                    };
                    crate::db::query(AssertSqlSafe(format!(
                        "UPDATE {table} SET name=?,html=?,text=?,markdown=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
                    )))
                    .bind(title)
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
                let replaced_html = existing
                    .as_ref()
                    .filter(|draft| draft.is_html_backed() && markdown_supplied)
                    .map(|draft| draft.html())
                    .or_else(|| {
                        (existing.is_none()
                            && markdown_supplied
                            && published_snapshot.markdown.is_empty()
                            && !published_snapshot.html.is_empty())
                        .then_some(published_snapshot.html.as_str())
                    });
                let _ = self
                    .record_legacy_draft_generation(
                        &mut tx,
                        &published_snapshot,
                        (actor.id(), id),
                        (base_revision, known_stale),
                        (&page.markdown, replaced_html),
                        preflight_base.as_ref(),
                        generation.is_some()
                            || legacy_expected_generation.is_some()
                            || existing
                                .as_ref()
                                .is_some_and(block_doc::PrivateDoc::is_v2_managed),
                    )
                    .await?;
                id
            };
            SavedDraft::Update(self.revision_on(&mut tx, page_id, id, "update_draft").await?)
        };
        let saved_generation = if generation.is_some() {
            self.actor_draft_generation_on(&mut tx, page_id, actor.id())
                .await?
        } else {
            0
        };
        tx.commit().await?;
        Ok((saved, saved_generation))
    }

    /// Publishes an own draft, writing version one and rebuilding grants in the same transaction.
    pub async fn publish_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        self.publish_draft_under(actor, page_id, input, None).await
    }

    /// Publishes an own draft, optionally assigning a visible parent in its current container.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let page = repo.publish_draft_under(actor, 8, &Default::default(), Some(7)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish_draft_under(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        page_parent: Option<u64>,
    ) -> DomainResult<Page> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.begin_domain().await?;
        let page = self
            .editable_page(&mut tx, actor, page_id, Permission::View)
            .await?;
        if !page.draft {
            self.require_editable_mirror_after_view(&mut tx, actor, &page.entity)
                .await?;
            return Err(DomainError::Invalid("page is already published"));
        }
        let book = page.entity.book_id.ok_or(DomainError::NotFound)?;
        let chapter = page.entity.chapter_id.filter(|id| *id != 0);
        let parent = self.lock_parent(&mut tx, book, chapter).await?;
        PermissionApplicator::new(self, actor)
            .require(&mut tx, &parent, Permission::PageCreate)
            .await?;
        let page_parent = page_parent.or(self.page_parent_on(&mut tx, page_id).await?);
        if let Some(id) = page_parent {
            self.validate_sub_page_parent_on(&mut tx, actor, book, chapter, id)
                .await?;
        }
        self.require_mirror_destination(&mut tx, book, parent.key).await?;
        if let Some(id) = page_parent {
            self.reparent_page_on(&mut tx, page_id, Some(id)).await?;
        }
        let (page, activity) = self.publish_on(&mut tx, actor, page, input, None).await?;
        self.emit_entity_event(&mut tx, EntityEvent::Published(key(page_id)))
            .await?;
        self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
            .await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
            .await?;
        let page = self.page_on(&mut tx, page_id).await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(page)
    }

    pub(crate) async fn publish_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        mut page: Page,
        input: &PageInput<'_>,
        priority: Option<u32>,
    ) -> DomainResult<(Page, ActivityEvent)> {
        let page_id = page.entity.key.id;
        let book = page.entity.book_id.ok_or(DomainError::NotFound)?;
        let chapter = page.entity.chapter_id.filter(|id| *id != 0);
        let body_supplied = input.html.is_some() || input.markdown.is_some();
        let private_draft = self.private_doc_on(db, actor, &page).await?;
        let preserved_doc = match private_draft.as_ref() {
            Some(draft) if !body_supplied => draft.validated_doc(),
            Some(draft) if draft_preserves_scene(draft, input, self.content, self.app_base_url.as_ref()) => {
                draft.validated_doc()
            }
            _ if !body_supplied => self.canonical_doc_on(db, &page).await?,
            _ => match self.canonical_doc_on(db, &page).await? {
                Some(doc)
                    if matches_stored_projection(
                        &page.html,
                        &page.markdown,
                        input,
                        self.content,
                        self.app_base_url.as_ref(),
                    ) =>
                {
                    Some(doc)
                }
                _ => None,
            },
        };
        let name = input
            .name
            .or_else(|| {
                (!body_supplied)
                    .then(|| private_draft.as_ref().map(block_doc::PrivateDoc::title))
                    .flatten()
                    .filter(|title| !title.is_empty())
            })
            .unwrap_or(&page.entity.name)
            .to_owned();
        self.rename(db, &mut page.entity, &name).await?;
        if let Some(doc) = &preserved_doc {
            // Preserve the private block draft's canonical document on a bodyless
            // initial publish or an unchanged legacy form submit of a scene draft.
            let meta_only = PageInput {
                name: None,
                html: None,
                markdown: None,
                ..input.clone()
            };
            self.apply_page_input(actor, &mut page, &meta_only)?;
            page.html = crate::doc::render_html(doc)?;
            page.markdown = crate::doc::render_markdown(doc)?;
            page.text = crate::doc::render_plain_text(doc);
        } else if !body_supplied && let Some(draft) = private_draft.as_ref() {
            let meta_only = PageInput {
                name: None,
                html: None,
                markdown: None,
                ..input.clone()
            };
            self.apply_page_input(actor, &mut page, &meta_only)?;
            if !draft.markdown().is_empty() {
                let draft_body = PageInput {
                    name: None,
                    html: Some(""),
                    markdown: Some(draft.markdown()),
                    ..Default::default()
                };
                self.apply_page_input(actor, &mut page, &draft_body)?;
            } else {
                page.html = draft.html().to_owned();
                page.text = draft.text().to_owned();
                page.markdown.clear();
            }
        } else {
            self.apply_page_input(actor, &mut page, input)?;
        }
        page.entity.priority = Some(match priority {
            Some(priority) => priority,
            None => self.next_priority(db, book, chapter).await?,
        });
        page.draft = false;
        page.revision_count = 1;
        self.write_page(db, actor, &page).await?;
        if let Some(doc) = &preserved_doc {
            self.write_canonical_doc(db, &page, doc).await?;
        } else {
            block_doc::invalidate_page_doc(db, &self.prefix, page_id).await?;
        }
        self.clear_update_draft(db, actor.id(), page_id).await?;
        JointPermissionBuilder(self)
            .rebuild(db, Some(key(page_id)), None)
            .await?;
        let summary = input
            .summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Initial publish");
        let revision = self
            .insert_revision_row(db, actor.id(), &page, "version", Some(summary))
            .await?;
        if let Some(doc) = &preserved_doc {
            self.write_revision_doc(db, revision, doc, 0).await?;
        }
        self.prune_revisions(db, page_id).await?;
        let activity = self
            .record_activity(db, actor.id(), "page_create", key(page_id), "")
            .await?;
        Ok((self.page_on(db, page_id).await?, activity))
    }

    /// Updates a published page, creating a version snapshot when content or changelog changes.
    pub async fn update_page(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
    ) -> DomainResult<Page> {
        self.update_page_with_location(actor, page_id, input, None).await
    }

    pub(crate) async fn update_page_with_location(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        api: Option<(Option<EntityKey>, Option<u32>)>,
    ) -> DomainResult<Page> {
        self.update_page_checked(actor, page_id, input, api, None)
            .await
            .map(|result| result.page)
    }

    /// Publishes Markdown source with atomic revision and draft-generation preconditions.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::revisions::PageInput;
    /// let input = PageInput { markdown: Some("# Notes"), expected_revision_count: Some(1), ..Default::default() };
    /// repo.publish_markdown_doc(actor, 7, &input, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish_markdown_doc(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        generation: u64,
    ) -> DomainResult<PageDocPublished> {
        self.update_page_checked(actor, page_id, input, None, Some(generation))
            .await
    }

    async fn update_page_checked(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageInput<'_>,
        api: Option<(Option<EntityKey>, Option<u32>)>,
        generation: Option<u64>,
    ) -> DomainResult<PageDocPublished> {
        let mut movement = None;
        let mut tx = self.begin_domain().await?;
        let refreshed;
        let (actor, mut page) = if let Some(generation) = generation {
            let (current_actor, page) = self
                .checked_markdown_editor_on(
                    &mut tx,
                    actor,
                    page_id,
                    input.expected_revision_count,
                    generation,
                    input.editor,
                )
                .await?;
            refreshed = current_actor;
            (&refreshed, page)
        } else {
            let page = self
                .editable_page(&mut tx, actor, page_id, Permission::Update)
                .await?;
            (actor, page)
        };
        if generation.is_some() {
            Self::require_doc_template_change(actor, &page, input.template)?;
            Self::validate_doc_tags(input.tags.as_deref())?;
        }
        let previous = page.entity.clone();
        if page.draft && api.is_none() {
            if generation.is_none() {
                return Err(DomainError::Invalid("page is not published"));
            }
            let book = page.entity.book_id.ok_or(DomainError::NotFound)?;
            let chapter = page.entity.chapter_id.filter(|id| *id != 0);
            let parent = self.lock_parent(&mut tx, book, chapter).await?;
            PermissionApplicator::new(self, actor)
                .require(&mut tx, &parent, Permission::PageCreate)
                .await?;
            if let Some(parent_id) = self.page_parent_on(&mut tx, page_id).await? {
                self.validate_sub_page_parent_on(&mut tx, actor, book, chapter, parent_id)
                    .await?;
            }
            let private = self.private_doc_on(&mut tx, actor, &page).await?;
            let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
            let actor_high_water = self
                .actor_draft_generation_on(&mut tx, page_id, actor.id())
                .await?;
            let draft_generation = self
                .advance_draft_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    high_water,
                    actor_high_water,
                    high_water.max(actor_high_water),
                )
                .await?;
            let mut publish_input = input.clone();
            if publish_input.name.is_none()
                && let Some(draft) = private.as_ref()
            {
                publish_input.name = Some(draft.title());
            }
            let (page, activity) = self
                .publish_on(&mut tx, actor, page, &publish_input, None)
                .await?;
            self.emit_entity_event(&mut tx, EntityEvent::Published(key(page_id)))
                .await?;
            self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
                .await?;
            crate::sorting::BookSorter::new(self)
                .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
                .await?;
            let page = self.page_on(&mut tx, page_id).await?;
            self.commit_with_activities(tx, [&activity]).await?;
            return Ok(PageDocPublished {
                page,
                draft_generation,
            });
        }
        check_revision_count(input.expected_revision_count, &page)?;
        let mut editor = input.editor;
        if let Some((parent, priority)) = api {
            let current = page
                .entity
                .chapter_id
                .filter(|id| *id != 0)
                .map(|id| EntityKey::new(id, EntityType::Chapter))
                .or_else(|| page.entity.book_id.map(|id| EntityKey::new(id, EntityType::Book)));
            if let Some(parent) = parent
                && (Some(parent) != current || self.page_parent_on(&mut tx, page_id).await?.is_some())
            {
                PermissionApplicator::new(self, actor)
                    .require(&mut tx, &page.entity, Permission::Delete)
                    .await?;
                let destination = self.lock_entity(&mut tx, parent).await?;
                if !PermissionApplicator::new(self, actor)
                    .check_on(&mut tx, &destination, Permission::View)
                    .await?
                {
                    return Err(DomainError::NotFound);
                }
                let (book, chapter) = if parent.kind == EntityType::Chapter {
                    (destination.book_id.ok_or(DomainError::NotFound)?, Some(parent.id))
                } else {
                    (parent.id, None)
                };
                (page.entity, movement) = self
                    .move_entity_on(&mut tx, actor, key(page_id), book, chapter)
                    .await?;
            }
            if let Some(priority) = priority {
                page.entity.priority = Some(priority);
            }
            if editor == Some("wysiwyg") && page.editor == "wysiwyg2024" {
                editor = Some("wysiwyg2024");
            }
        }
        let input = PageInput {
            editor,
            ..input.clone()
        };
        let body_supplied = input.html.is_some() || input.markdown.is_some();
        let private_draft = if (api.is_none() && generation.is_none()) || !body_supplied {
            self.private_doc_on(&mut tx, actor, &page).await?
        } else {
            None
        };
        let private_stale = if let Some(draft) = private_draft.as_ref() {
            draft.is_stale(&page, self.latest_version_on(&mut tx, page_id).await?)
        } else {
            false
        };
        if api.is_none()
            && generation.is_none()
            && body_supplied
            && private_stale
            && let Some(draft) = private_draft.as_ref()
        {
            return Err(DomainError::RevisionConflict {
                expected: draft.base_revision().unwrap_or(0),
                actual: page.revision_count,
                updated_at: page.entity.updated_at,
            });
        }
        let preserved_scene_doc = if api.is_none()
            && generation.is_none()
            && body_supplied
            && !private_stale
            && let Some(draft) = private_draft.as_ref()
            && draft_preserves_scene(draft, &input, self.content, self.app_base_url.as_ref())
        {
            draft.validated_doc()
        } else {
            None
        };
        let (source, mut input) = if let Some(doc) = &preserved_scene_doc {
            let rendered_html = crate::doc::render_html(doc)?;
            let rendered_md = crate::doc::render_markdown(doc)?;
            let meta_only = PageInput {
                html: None,
                markdown: None,
                ..input
            };
            (
                VersionSource::CanonicalDoc {
                    doc,
                    html: rendered_html,
                    markdown: rendered_md,
                },
                meta_only,
            )
        } else {
            (VersionSource::Input, input)
        };
        if matches!(source, VersionSource::Input)
            && api.is_none()
            && self.canonical_doc_on(&mut tx, &page).await?.is_some()
            && matches_stored_projection(
                &page.html,
                &page.markdown,
                &input,
                self.content,
                self.app_base_url.as_ref(),
            )
        {
            // Publishing unchanged derived Markdown or WYSIWYG HTML over a canonical
            // block page (from v2 or legacy forms) must preserve the canonical document.
            input.markdown = None;
            input.html = None;
        }
        let draft_generation = if generation.is_some() {
            let actor_high_water = self
                .actor_draft_generation_on(&mut tx, page_id, actor.id())
                .await?;
            if body_supplied && let Some(draft) = self.private_doc_on(&mut tx, actor, &page).await? {
                let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
                self.advance_draft_generation(
                    &mut tx,
                    page_id,
                    actor.id(),
                    high_water,
                    actor_high_water,
                    draft.generation(),
                )
                .await?
            } else {
                actor_high_water
            }
        } else {
            0
        };
        self.require_mirror_editable(&mut tx, key(page_id)).await?;
        let (page, activity) = self
            .update_version(
                &mut tx,
                actor,
                page,
                &input,
                VersionUpdate::Publish {
                    clear_draft: body_supplied && api.is_none(),
                    record_metadata: generation.is_some(),
                },
                source,
            )
            .await?;
        if !body_supplied
            && !private_stale
            && let Some(draft) = private_draft.as_ref()
        {
            self.rebase_private_draft_revision(
                &mut tx,
                draft,
                page.revision_count,
                &previous.name,
                &page.entity.name,
            )
            .await?;
        }
        self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
            .await?;
        self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
            .await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
            .await?;
        let page = self.page_on(&mut tx, page_id).await?;
        self.commit_with_activities(tx, movement.iter().chain([&activity]))
            .await?;
        Ok(PageDocPublished {
            page,
            draft_generation,
        })
    }

    pub(crate) fn validate_doc_tags(tags: Option<&[crate::collaboration::Tag]>) -> DomainResult<()> {
        if tags.is_some_and(|tags| tags.len() > 50) {
            return Err(DomainError::Invalid("a page edit can save at most 50 tags"));
        }
        Ok(())
    }

    fn require_doc_template_change(actor: &UserContext, page: &Page, flag: Option<bool>) -> DomainResult<()> {
        if flag.is_some_and(|flag| flag != page.template) {
            actor.require(Permission::TemplatesManage)?;
        }
        Ok(())
    }

    pub(crate) async fn write_mirror_version(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: Page,
        input: &PageInput<'_>,
    ) -> DomainResult<ActivityEvent> {
        let (_, activity) = self
            .update_version(
                db,
                actor,
                page,
                input,
                VersionUpdate::Publish {
                    clear_draft: false,
                    record_metadata: false,
                },
                VersionSource::Input,
            )
            .await?;
        Ok(activity)
    }

    async fn update_version(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        mut page: Page,
        input: &PageInput<'_>,
        mode: VersionUpdate,
        source: VersionSource<'_>,
    ) -> DomainResult<(Page, ActivityEvent)> {
        let restore = matches!(mode, VersionUpdate::Restore);
        let clear_draft = matches!(
            mode,
            VersionUpdate::Publish {
                clear_draft: true,
                ..
            }
        );
        if page.draft && restore {
            return Err(DomainError::Invalid("page is not published"));
        }
        let id = page.entity.key.id;
        let old = (
            page.entity.name.clone(),
            page.html.clone(),
            page.markdown.clone(),
            page.template,
        );
        let prev_canonical = match &source {
            VersionSource::RestoreDoc(_) | VersionSource::CanonicalDoc { .. } => {
                self.canonical_doc_on(db, &page).await?
            }
            _ => None,
        };
        let summary = input.summary.map(str::trim).unwrap_or_default();
        if let Some(name) = input.name {
            self.rename(db, &mut page.entity, name).await?;
        }
        let preserved_html = matches!(source, VersionSource::PreservedHtml { .. });
        let restore_doc = match source {
            VersionSource::RestoreDoc(doc) => {
                page.html = input.html.unwrap_or_default().into();
                page.markdown = input.markdown.unwrap_or_default().into();
                page.text = crate::doc::render_plain_text(doc);
                Some(doc)
            }
            VersionSource::CanonicalDoc { doc, html, markdown } => {
                self.apply_page_input(actor, &mut page, input)?;
                page.html = html;
                page.markdown = markdown;
                page.text = crate::doc::render_plain_text(doc);
                Some(doc)
            }
            VersionSource::PreservedHtml { html, text } => {
                self.apply_page_input(actor, &mut page, input)?;
                page.html = html.into();
                page.text = text.into();
                page.markdown.clear();
                None
            }
            VersionSource::Input => {
                self.apply_page_input(actor, &mut page, input)?;
                None
            }
        };
        let doc_changed = restore_doc.is_some_and(|doc| {
            prev_canonical
                .as_ref()
                .is_none_or(|prev| prev.as_json() != doc.as_json())
        });
        let metadata_changed = matches!(
            mode,
            VersionUpdate::Publish {
                record_metadata: true,
                ..
            }
        ) && (old.3 != page.template || input.tags.is_some());
        let changed = restore
            || metadata_changed
            || doc_changed
            || !summary.is_empty()
            || old.0 != page.entity.name
            || old.1 != page.html
            || old.2 != page.markdown;
        page.revision_count = page
            .revision_count
            .checked_add(1)
            .ok_or(DomainError::Invalid("revision limit exceeded"))?;
        self.write_page(db, actor, &page).await?;
        if clear_draft {
            self.clear_update_draft(db, actor.id(), id).await?;
        }
        let content_written = restore || preserved_html || input.html.is_some() || input.markdown.is_some();
        let mut invalidated = false;
        let retained_doc;
        let revision_doc = if let Some(doc) = restore_doc {
            self.write_canonical_doc(db, &page, doc).await?;
            Some(doc)
        } else if content_written {
            invalidated = block_doc::invalidate_page_doc(db, &self.prefix, id).await?;
            None
        } else {
            retained_doc = self.canonical_doc_on(db, &page).await?;
            retained_doc.as_ref()
        };
        if changed || invalidated {
            let revision = self
                .insert_revision_row(db, actor.id(), &page, "version", Some(summary))
                .await?;
            if let Some(doc) = revision_doc {
                self.write_revision_doc(db, revision, doc, 0).await?;
            }
            self.prune_revisions(db, id).await?;
        }
        let event = if restore { "page_restore" } else { "page_update" };
        let activity = self.record_activity(db, actor.id(), event, key(id), "").await?;
        Ok((self.page_on(db, id).await?, activity))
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
        if input.html.is_some() || input.markdown.is_some() {
            let markdown = input.markdown.unwrap_or_default();
            if !markdown.is_empty() || input.html.is_some() {
                (page.text, page.html) =
                    prepare_page_content(self.content, input.html.unwrap_or_default(), markdown)?;
            } else if !page.markdown.is_empty() {
                (page.text, page.html) = self.content.prepare("")?;
            }
            page.markdown = markdown.into();
        }
        if let Some(editor) = input.editor.filter(|_| actor.has(Permission::EditorChange)) {
            if crate::editors::Editor::parse(editor).is_none() {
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
    pub(crate) async fn page_on(&self, db: &mut DbConn, id: u64) -> DomainResult<Page> {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        crate::db::query_as(AssertSqlSafe(format!("SELECT e.*,p.* FROM {entities} e JOIN {pages} p ON p.page_id=e.id WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL")))
            .bind(id).bind("page").fetch_optional(&mut *db).await?.ok_or(DomainError::NotFound)
    }

    pub(crate) async fn require_draft_owner(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        entity: &Entity,
    ) -> DomainResult<()> {
        if self.draft_visible_to(db, actor, entity).await? {
            Ok(())
        } else {
            Err(DomainError::NotFound)
        }
    }

    pub(crate) async fn draft_visible_to(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        entity: &Entity,
    ) -> DomainResult<bool> {
        let pages = self.table("entity_page_data");
        let draft: bool = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT draft FROM {pages} WHERE page_id=?"
        )))
        .bind(entity.key.id)
        .fetch_one(&mut *db)
        .await?;
        Ok(!draft || (!actor.is_guest() && entity.owned_by == Some(actor.id())))
    }

    async fn editable_page(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        action: Permission,
    ) -> DomainResult<Page> {
        let row = self.lock_entity(db, key(id)).await?;
        let access = PermissionApplicator::new(self, actor);
        self.require_draft_owner(db, actor, &row).await?;
        self.require_page_hierarchy_on(db, actor, id).await?;
        access.require(db, &row, Permission::View).await?;
        if action != Permission::View {
            access.require(db, &row, action).await?;
        }
        self.page_on(db, id).await
    }

    // Some draft operations ordinarily check only visibility. Disclose a
    // mirrored source to callers who also hold the page's update permission.
    async fn require_editable_mirror_after_view(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: &Entity,
    ) -> DomainResult<()> {
        if !self.mirror_write
            && let Some(source_path) =
                crate::mirror::store::mirrored_source_path(db, &self.prefix, page.key).await?
        {
            PermissionApplicator::new(self, actor)
                .require(db, page, Permission::Update)
                .await?;
            return Err(DomainError::MirroredReadOnly {
                kind: page.key.kind,
                source_path,
            });
        }
        Ok(())
    }

    async fn write_page(&self, db: &mut DbConn, actor: &UserContext, page: &Page) -> DomainResult<()> {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        crate::db::query(AssertSqlSafe(format!("UPDATE {entities} SET name=?,slug=?,priority=?,updated_by=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=?")))
            .bind(&page.entity.name).bind(&page.entity.slug).bind(page.entity.priority).bind(actor.id()).bind(page.entity.key.id).bind("page")
            .execute(&mut *db).await?;
        crate::db::query(AssertSqlSafe(format!("UPDATE {pages} SET draft=?,template=?,revision_count=?,editor=?,html=?,text=?,markdown=? WHERE page_id=?")))
            .bind(page.draft).bind(page.template).bind(page.revision_count).bind(&page.editor).bind(&page.html).bind(&page.text).bind(&page.markdown).bind(page.entity.key.id)
            .execute(&mut *db).await?;
        Ok(())
    }

    pub(crate) async fn insert_revision(
        &self,
        db: &mut DbConn,
        actor: u32,
        page: &Page,
        kind: &'static str,
        summary: Option<&str>,
    ) -> DomainResult<u32> {
        let id = self.insert_revision_row(db, actor, page, kind, summary).await?;
        if kind == "version" {
            self.prune_revisions(db, page.entity.key.id).await?;
        }
        Ok(id)
    }

    async fn insert_revision_row(
        &self,
        db: &mut DbConn,
        actor: u32,
        page: &Page,
        kind: &'static str,
        summary: Option<&str>,
    ) -> DomainResult<u32> {
        let table = self.table("page_revisions");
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
        let id = crate::db::query(AssertSqlSafe(format!("INSERT INTO {table} (page_id,name,html,text,created_by,created_at,updated_at,slug,book_slug,type,markdown,summary,revision_number) VALUES (?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP,?,?,?,?,?,?)")))
            .bind(page.entity.key.id).bind(&page.entity.name).bind(&page.html).bind(&page.text).bind(actor).bind(&page.entity.slug).bind(book)
            .bind(kind).bind(&page.markdown).bind(summary).bind(number).insert_id(&mut *db).await?;
        self.insert_mcp_attribution(db, crate::mcp::attribution::Target::Revision, id)
            .await?;
        u32::try_from(id).map_err(|_| DomainError::Invalid("revision ID exceeds storage range"))
    }

    async fn revision_on(
        &self,
        db: &mut DbConn,
        page: u64,
        revision: u32,
        kind: &str,
    ) -> DomainResult<Revision> {
        let table = self.table("page_revisions");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE page_id=? AND id=? AND type=?"
        )))
        .bind(page)
        .bind(revision)
        .bind(kind)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn prune_revisions(&self, db: &mut DbConn, page: u64) -> DomainResult<()> {
        let Some(limit) = self.content.revision_limit else {
            return Ok(());
        };
        let table = self.table("page_revisions");
        let excess: Vec<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE page_id=? AND type='version' ORDER BY created_at{},id DESC LIMIT 10 OFFSET ?",
            self.kind().desc()
        )))
        .bind(page)
        .bind(limit)
        .fetch_all(&mut *db)
        .await?;
        if !excess.is_empty() {
            let mut query = QueryBuilder::new(format!("DELETE FROM {table} WHERE id IN ("));
            let mut ids = query.separated(",");
            for id in excess {
                ids.push_bind(id);
            }
            query.push(")").build().execute(&mut *db).await?;
        }
        Ok(())
    }

    /// Lists historical published versions of a visible page.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let history = repo.list_revisions(actor, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_revisions(&self, actor: &UserContext, page: u64) -> DomainResult<Vec<Revision>> {
        actor.require(Permission::RevisionViewAll)?;
        let mut query = self.visible_revisions(actor, page, "r.*");
        query
            .push(" ORDER BY r.created_at")
            .push(self.kind().desc())
            .push(",r.id DESC");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Reads the current version number of a visible published page without its body.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let version = repo.visible_revision_number(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_revision_number(&self, actor: &UserContext, page: u64) -> DomainResult<Option<u32>> {
        actor.require(Permission::RevisionViewAll)?;
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut query = QueryBuilder::new(format!(
            "SELECT p.revision_count FROM {entities} e JOIN {pages} p ON p.page_id=e.id WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND e.id="
        ));
        query.push_bind(page);
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut query);
        Ok(query.build_query_scalar().fetch_optional(&self.pool).await?)
    }

    /// Lists one page of revision headers without reading any saved page bodies.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let first = repo.list_revisions_meta(actor, 1, 25, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_revisions_meta(
        &self,
        actor: &UserContext,
        page: u64,
        limit: u32,
        offset: u64,
    ) -> DomainResult<Vec<RevisionMeta>> {
        actor.require(Permission::RevisionViewAll)?;
        let mut query = self.visible_revisions(actor, page,
            "r.id,r.name,r.created_by,r.created_at,r.summary,r.revision_number,(LENGTH(r.markdown)>0) AS is_markdown");
        query
            .push(" ORDER BY r.created_at")
            .push(self.kind().desc())
            .push(",r.id DESC LIMIT ")
            .push_bind(limit.min(101))
            .push(" OFFSET ")
            .push_bind(offset);
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Lists a page of revision headers in revision ID order.
    ///
    /// ```no_run
    /// # async fn list(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let oldest_first = repo.list_revisions_by_id(actor, 1, false, 25, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_revisions_by_id(
        &self,
        actor: &UserContext,
        page: u64,
        descending: bool,
        limit: u32,
        offset: u64,
    ) -> DomainResult<Vec<RevisionMeta>> {
        actor.require(Permission::RevisionViewAll)?;
        let mut query = self.visible_revisions(actor, page,
            "r.id,r.name,r.created_by,r.created_at,r.summary,r.revision_number,(LENGTH(r.markdown)>0) AS is_markdown");
        query
            .push(if descending {
                " ORDER BY r.id DESC"
            } else {
                " ORDER BY r.id ASC"
            })
            .push(" LIMIT ")
            .push_bind(limit.min(101))
            .push(" OFFSET ")
            .push_bind(offset);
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
        let mut query = self.visible_revisions(actor, page, "r.*");
        query.push(" AND r.id=").push_bind(revision);
        Ok(query.build_query_as().fetch_optional(&self.pool).await?)
    }

    /// Finds the highest published revision ID below the requested one, on the same visible page.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let previous = repo.previous_revision(actor, 7, 42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn previous_revision(
        &self,
        actor: &UserContext,
        page: u64,
        revision: u32,
    ) -> DomainResult<Option<Revision>> {
        actor.require(Permission::RevisionViewAll)?;
        let mut query = self.visible_revisions(actor, page, "r.*");
        query
            .push(" AND r.id<")
            .push_bind(revision)
            .push(" ORDER BY r.id DESC LIMIT 1");
        Ok(query.build_query_as().fetch_optional(&self.pool).await?)
    }

    fn visible_revisions(&self, actor: &UserContext, page: u64, select: &'static str) -> QueryBuilder {
        let table = self.table("page_revisions");
        let mut query = QueryBuilder::new(format!("SELECT {select} FROM {table} r WHERE r.page_id="));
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
        self.restore_revision_checked(actor, page, revision, None).await
    }

    /// Restores a version only if the optional revision count still matches.
    ///
    /// Requires revision history access and permission to view and update the page.
    pub async fn restore_revision_checked(
        &self,
        actor: &UserContext,
        page: u64,
        revision: u32,
        expected_revision_count: Option<u32>,
    ) -> DomainResult<Page> {
        actor.require(Permission::RevisionViewAll)?;
        let mut tx = self.begin_domain().await?;
        let current = self
            .editable_page(&mut tx, actor, page, Permission::Update)
            .await?;
        self.require_mirror_editable(&mut tx, key(page)).await?;
        check_revision_count(expected_revision_count, &current)?;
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
        let previous = current.entity.clone();
        let doc = self.restorable_doc(&mut tx, &old).await?;
        let source = doc
            .as_ref()
            .map_or(VersionSource::Input, VersionSource::RestoreDoc);
        let (mut out, restored) = self
            .update_version(&mut tx, actor, current, &input, VersionUpdate::Restore, source)
            .await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(&mut tx, out.entity.book_id, &[out.entity.key])
            .await?;
        out.entity = self.lock_entity(&mut tx, out.entity.key).await?;
        let activity = self
            .record_revision_activity(&mut tx, actor, "revision_restore", &old)
            .await?;
        self.emit_entity_event(&mut tx, EntityEvent::Updated(&previous))
            .await?;
        self.commit_with_activities(tx, [&restored, &activity]).await?;
        Ok(out)
    }

    /// Removes an old published snapshot. The current snapshot is protected.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.delete_revision(actor, 7, 42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn delete_revision(&self, actor: &UserContext, page: u64, revision: u32) -> DomainResult<()> {
        actor.require(Permission::RevisionViewAll)?;
        let mut tx = self.begin_domain().await?;
        self.editable_page(&mut tx, actor, page, Permission::Delete)
            .await?;
        self.require_mirror_editable(&mut tx, key(page)).await?;
        let table = self.table("page_revisions");
        let latest: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE page_id=? AND type=? ORDER BY created_at{},id DESC LIMIT 1",
            self.kind().desc()
        )))
        .bind(page)
        .bind("version")
        .fetch_optional(&mut *tx)
        .await?;
        if latest == Some(revision) {
            return Err(DomainError::Invalid("cannot delete the current revision"));
        }
        let old = self.revision_on(&mut tx, page, revision, "version").await?;
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE id=? AND page_id=? AND type=?"
        )))
        .bind(revision)
        .bind(page)
        .bind("version")
        .execute(&mut *tx)
        .await?;
        let activity = self
            .record_revision_activity(&mut tx, actor, "revision_delete", &old)
            .await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(())
    }

    async fn record_revision_activity(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        event: &'static str,
        revision: &Revision,
    ) -> DomainResult<ActivityEvent> {
        let detail = format!(
            "Revision #{} (ID: {}) for page ID {}",
            revision.revision_number, revision.id, revision.page_id
        );
        let mut activity = self
            .record_activity_on(
                db,
                actor.id(),
                event,
                (u64::from(revision.id), "revision"),
                &detail,
            )
            .await?;
        activity.related_item = Some(crate::webhooks::revision_snapshot(revision));
        let current = self.page_on(db, revision.page_id).await?;
        if let Some(book) = current.entity.book_id {
            let book = self
                .lock_entity(db, EntityKey::new(book, EntityType::Book))
                .await?;
            activity.related_path = vec![
                "books".into(),
                book.slug,
                "page".into(),
                current.entity.slug,
                "revisions".into(),
                revision.id.to_string(),
            ];
        }
        Ok(activity)
    }

    /// Removes the actor's autosave for a visible page.
    ///
    /// Refuses unversioned removal of a generation-managed v2 private draft; use
    /// [`Repository::destroy_user_draft_checked`] when supplying an observed generation token.
    pub async fn destroy_user_draft(&self, actor: &UserContext, page: u64) -> DomainResult<()> {
        self.destroy_user_draft_checked(actor, page, None).await
    }

    /// Removes the actor's autosave for a visible page while honoring an optional
    /// caller-observed draft generation.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.destroy_user_draft_checked(actor, 7, Some(3)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn destroy_user_draft_checked(
        &self,
        actor: &UserContext,
        page: u64,
        expected_draft_generation: Option<u64>,
    ) -> DomainResult<()> {
        let mut tx = self.begin_domain().await?;
        let current_page = self.editable_page(&mut tx, actor, page, Permission::View).await?;
        self.require_editable_mirror_after_view(&mut tx, actor, &current_page.entity)
            .await?;
        if !actor.is_guest() {
            let draft = self.private_doc_on(&mut tx, actor, &current_page).await?;
            let high_water = self.draft_high_water_on(&mut tx, page).await?;
            let actor_high_water = self.actor_draft_generation_on(&mut tx, page, actor.id()).await?;
            let current = if current_page.draft {
                high_water.max(actor_high_water)
            } else {
                draft
                    .as_ref()
                    .map_or(actor_high_water, |d| d.generation().max(actor_high_water))
            };
            if let Some(expected) = expected_draft_generation {
                if expected != current {
                    return Err(DomainError::DraftGenerationConflict {
                        expected,
                        actual: current,
                    });
                }
            } else if draft.as_ref().is_some_and(block_doc::PrivateDoc::is_v2_managed) {
                return Err(DomainError::DraftGenerationConflict {
                    expected: 0,
                    actual: current,
                });
            }
            if let Some(draft) = draft {
                self.advance_draft_generation(
                    &mut tx,
                    page,
                    actor.id(),
                    high_water,
                    actor_high_water,
                    draft.generation(),
                )
                .await?;
            }
            self.clear_update_draft(&mut tx, actor.id(), page).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn clear_update_draft(&self, db: &mut DbConn, actor: u32, page: u64) -> sqlx::Result<bool> {
        let table = self.table("page_revisions");
        let removed = crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE page_id=? AND created_by=? AND type=?"
        )))
        .bind(page)
        .bind(actor)
        .bind("update_draft")
        .execute(&mut *db)
        .await?;
        Ok(removed.rows_affected() != 0)
    }
}

impl Repository {
    /// Counts other members' update drafts newer than the page and at most an
    /// hour old. Returns an author's name for the single-editor warning.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (count, _) = repo.active_page_editors(actor, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn active_page_editors(
        &self,
        actor: &UserContext,
        page: u64,
    ) -> DomainResult<(i64, Option<String>)> {
        let mut tx = self.pool.begin_write().await?;
        let page = self
            .editable_page(&mut tx, actor, page, Permission::Update)
            .await?;
        let revisions = self.table("page_revisions");
        let users = self.table("users");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT COUNT(*),MIN(u.name) FROM {revisions} r LEFT JOIN {users} u ON u.id=r.created_by
             WHERE r.page_id=? AND r.type='update_draft' AND r.created_by<>?
             AND r.updated_at>? AND r.updated_at>=?"
        )))
        .bind(page.entity.key.id)
        .bind(actor.id())
        .bind(page.entity.updated_at)
        .bind(time::OffsetDateTime::now_utc() - time::Duration::hours(1))
        .fetch_one(&mut *tx)
        .await?)
    }

    /// Loads a visible page's autosave for the current member only.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let draft = repo.user_draft(actor, 42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn user_draft(&self, actor: &UserContext, page: u64) -> DomainResult<Option<Revision>> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.pool.begin_write().await?;
        let current = self.editable_page(&mut tx, actor, page, Permission::View).await?;
        let access = PermissionApplicator::new(self, actor);
        if current.draft {
            let parent = self
                .lock_parent(
                    &mut tx,
                    current.entity.book_id.ok_or(DomainError::NotFound)?,
                    current.entity.chapter_id.filter(|id| *id != 0),
                )
                .await?;
            access.require(&mut tx, &parent, Permission::PageCreate).await?;
        } else {
            access
                .require(&mut tx, &current.entity, Permission::Update)
                .await?;
        }
        let table = self.table("page_revisions");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE page_id=? AND created_by=? AND type=? ORDER BY created_at{},id DESC LIMIT 1", self.kind().desc()
        )))
        .bind(page)
        .bind(actor.id())
        .bind("update_draft")
        .fetch_optional(&mut *tx)
        .await?)
    }
}

/// Computes visual HTML changes. Apply the configured content filter before
/// rendering this output, just as for other stored page HTML.
///
/// ```
/// use oxshelf_core::revisions::revision_diff;
/// assert!(revision_diff("<p>old</p>", "<p>new</p>").contains("<ins"));
/// ```
pub fn revision_diff(before: &str, after: &str) -> String {
    laravel_rust_htmldiff::Diff::execute(before, after)
        .unwrap_or_else(|_| revision_diff_preview(before, after))
}

/// Filters a visual revision diff according to the independently selected
/// BookStack content filtering flags.
///
/// ```
/// use oxshelf_core::{config::OxShelfConfig, revisions::filter_revision_diff};
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_CONTENT_FILTERING", "j")])?;
/// assert!(filter_revision_diff(&config, "<p onclick='x()'>Text</p>")?.contains("<p>Text</p>"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn filter_revision_diff(config: &crate::config::OxShelfConfig, html: &str) -> DomainResult<String> {
    let flags = config
        .get("APP_CONTENT_FILTERING")
        .unwrap_or_else(|| {
            if config
                .get("ALLOW_CONTENT_SCRIPTS")
                .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "(true)" | "1"))
            {
                ""
            } else {
                "jhfa"
            }
        })
        .to_ascii_lowercase();
    let flags = match flags.as_str() {
        "true" | "(true)" | "1" => "jhfa",
        "false" | "(false)" | "0" => "",
        value => value,
    };
    if flags.is_empty() {
        return Ok(html.to_owned());
    }
    let javascript = flags.contains('j');
    let forms = flags.contains('f');
    let non_content = flags.contains('h');
    let document = dom_query::Document::fragment(html);
    for node in document.select("*").nodes() {
        let Some(name) = node.node_name() else { continue };
        let name: &str = name.as_ref();
        let contains = |attr: &str, part: &str| {
            node.attr(attr)
                .is_some_and(|value| value.to_ascii_lowercase().contains(part))
        };
        if (javascript
            && (name == "script"
                || ["href", "action", "formaction", "src", "data"]
                    .iter()
                    .any(|attr| contains(attr, "javascript:"))
                || ["src", "data"].iter().any(|attr| contains(attr, "data:"))
                || node.has_attr("srcdoc")))
            || (non_content && matches!(name, "link" | "style" | "meta" | "title" | "template"))
            || (forms
                && (matches!(name, "form" | "fieldset" | "button" | "textarea" | "select")
                    || (name == "input"
                        && node
                            .attr("type")
                            .is_none_or(|value| !value.eq_ignore_ascii_case("checkbox")))))
        {
            node.remove_from_parent();
            continue;
        }
        for attr in node.attrs() {
            let name: &str = attr.name.local.as_ref();
            if (javascript
                && (name.starts_with("on")
                    || attr
                        .name
                        .prefix
                        .as_ref()
                        .is_some_and(|prefix| AsRef::<str>::as_ref(prefix) == "xlink")
                    || (node.is("svg, svg *")
                        && ["data:", "javascript:"]
                            .iter()
                            .any(|value| attr.value.to_ascii_lowercase().contains(value)))))
                || (forms && matches!(name, "form" | "formaction" | "formmethod" | "formtarget"))
            {
                node.remove_attr(name);
            }
        }
    }
    let html = document.select("html").inner_html().to_string();
    if flags.contains('a') {
        ContentOptions::default().prepare(&html).map(|(_, html)| html)
    } else {
        Ok(html)
    }
}

#[derive(Clone, Copy)]
enum VersionUpdate {
    Publish {
        clear_draft: bool,
        record_metadata: bool,
    },
    Restore,
}

enum VersionSource<'a> {
    Input,
    RestoreDoc(&'a crate::doc::Doc),
    CanonicalDoc {
        doc: &'a crate::doc::Doc,
        html: String,
        markdown: String,
    },
    PreservedHtml {
        html: &'a str,
        text: &'a str,
    },
}

fn same_line_endings(a: &str, b: &str) -> bool {
    a == b || a.replace("\r\n", "\n") == b.replace("\r\n", "\n")
}

fn matches_stored_projection(
    stored_html: &str,
    stored_markdown: &str,
    input: &PageInput<'_>,
    content: ContentOptions,
    app_base_url: Option<&url::Url>,
) -> bool {
    if input.html.is_none() && input.markdown.is_none() {
        return true;
    }
    let matches_markdown = input
        .markdown
        .is_some_and(|md| same_line_endings(md, stored_markdown))
        && (!stored_markdown.is_empty()
            || input.html.is_none_or(|html| {
                html.is_empty() || crate::doc::html_equivalent(html, stored_html, app_base_url)
            }));
    if matches_markdown {
        return true;
    }
    if !input
        .markdown
        .is_none_or(|md| md.is_empty() || same_line_endings(md, stored_markdown))
    {
        return false;
    }
    let Some(submitted_html) = input.html else {
        return false;
    };
    if crate::doc::html_equivalent(submitted_html, stored_html, app_base_url) {
        return true;
    }
    if !stored_markdown.is_empty() {
        if let Ok(md_html) = crate::markdown::markdown_to_html(stored_markdown) {
            if crate::doc::html_equivalent(submitted_html, &md_html, app_base_url) {
                return true;
            }
            if let Ok((_, purified)) = ContentOptions::default().prepare(&md_html)
                && crate::doc::html_equivalent(submitted_html, &purified, app_base_url)
            {
                return true;
            }
            if let Ok((_, purified)) = content.prepare(&md_html)
                && crate::doc::html_equivalent(submitted_html, &purified, app_base_url)
            {
                return true;
            }
        }
    } else {
        if let Ok((_, purified)) = ContentOptions::default().prepare(stored_html)
            && crate::doc::html_equivalent(submitted_html, &purified, app_base_url)
        {
            return true;
        }
        if let Ok((_, purified)) = content.prepare(stored_html)
            && crate::doc::html_equivalent(submitted_html, &purified, app_base_url)
        {
            return true;
        }
    }
    false
}

fn draft_preserves_scene(
    draft: &block_doc::PrivateDoc,
    input: &PageInput<'_>,
    content: ContentOptions,
    app_base_url: Option<&url::Url>,
) -> bool {
    draft.has_block_only_scene()
        && matches_stored_projection(draft.html(), draft.markdown(), input, content, app_base_url)
}

fn scene_loss_warnings(
    draft: &block_doc::PrivateDoc,
    base: &Page,
    has_canonical: bool,
    preflight_base: Option<&(String, String, Option<String>)>,
) -> Vec<String> {
    let mut warnings = draft.warnings();
    if !has_canonical {
        let base_warnings = match preflight_base {
            Some((html, md, cached)) if html == &base.html && md == &base.markdown => {
                block_doc::decode_warning_messages(cached.as_deref())
            }
            _ => block_doc::legacy_warning_messages(&base.html, &base.markdown),
        };
        warnings.extend(base_warnings);
    }
    if !warnings.iter().any(|w| w == block_doc::SCENE_LOSS_WARNING) {
        warnings.push(block_doc::SCENE_LOSS_WARNING.into());
    }
    warnings.sort_unstable();
    warnings.dedup();
    warnings
}

/// Returns a bounded, inert preview when visual diffing or filtering fails.
///
/// ```
/// use oxshelf_core::revisions::revision_diff_preview;
/// assert!(revision_diff_preview("", "<p>new</p>").contains("&lt;p&gt;"));
/// ```
pub fn revision_diff_preview(before: &str, after: &str) -> String {
    const PREVIEW_BYTES: usize = 8 * 1024;
    let mut output = String::from("<pre class=\"revision-source-diff\">");
    for (tag, class, source) in [("del", "diffdel", before), ("ins", "diffins", after)] {
        if source.is_empty() {
            continue;
        }
        let end = source.floor_char_boundary(PREVIEW_BYTES.min(source.len()));
        let escaped = crate::markdown::escape(&source[..end]);
        output.push_str(&format!("<{tag} class=\"{class}\">{escaped}</{tag}>"));
        if end < source.len() {
            output.push_str(" [revision preview truncated]\n");
        }
    }
    output.push_str("</pre>");
    output
}

#[cfg(test)]
mod diff_budget_tests {
    use super::{filter_revision_diff, revision_diff};

    #[test]
    fn oversized_revisions_use_bounded_escaped_utf8_previews() {
        let replacements = [format!("<script>é{}", "é".repeat(3_000_000))];
        for before in replacements {
            let after = before.replace("script", "iframe");
            let diff = revision_diff(&before, &after);
            assert!(diff.contains("&lt;script&gt;") && diff.contains("&lt;iframe&gt;"));
            assert!(!diff.contains("<script>") && !diff.contains("<iframe>"));
            assert_eq!(diff.matches("[revision preview truncated]").count(), 2);
            assert!(diff.len() < 100_000);
            assert!(diff.ends_with("</pre>"));
        }
    }
    #[test]
    fn visual_diff_word_and_first_revision_markup() {
        let diff = revision_diff("<p>Some old words.</p>", "<p>Some new words.</p>");
        assert!(
            diff.contains(">old</del>") && diff.contains(">new</ins>"),
            "{diff}"
        );
        let first = revision_diff("", "<p>first</p>");
        assert!(first.contains(">first</ins>"), "{first}");
        assert_eq!(revision_diff("", ""), "");
    }

    #[test]
    fn diff_flags_are_independent() -> Result<(), Box<dyn std::error::Error>> {
        let raw = "<style>.style-marker { color: red }</style><script>danger()</script><p onclick='danger()'><ins class='diffins'>new</ins><del class='diffdel'>old</del></p><form><input name='field'></form>";
        let config = |flags| {
            crate::config::OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("APP_CONTENT_FILTERING", flags),
            ])
        };
        let j = filter_revision_diff(&config("j")?, raw)?;
        assert!(!j.contains("danger") && j.contains("style-marker") && j.contains("<form"));
        let all = filter_revision_diff(&config("jhfa")?, raw)?;
        assert!(!all.contains("danger") && !all.contains("style-marker") && !all.contains("<form"));
        assert!(all.contains("<ins class=\"diffins\">") && all.contains("<del class=\"diffdel\">"));
        let allow_scripts = crate::config::OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("ALLOW_CONTENT_SCRIPTS", "true"),
        ])?;
        assert_eq!(filter_revision_diff(&allow_scripts, raw)?, raw);
        assert_eq!(filter_revision_diff(&config("")?, raw)?, raw);
        Ok(())
    }
}
