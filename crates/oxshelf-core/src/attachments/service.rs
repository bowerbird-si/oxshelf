use std::collections::HashSet;

use crate::db::DbConn;
use serde::Serialize;
use sqlx::AssertSqlSafe;
use tokio::fs::File;
use url::Url;

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    media::{
        MediaStorage, StoredObject, owns,
        storage::{Disk, nonce, upload_folder},
    },
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};

const SELECT: &str =
    "id,name,path,extension,uploaded_to,external,\"order\",created_by,updated_by,created_at,updated_at";

/// Attachment metadata. JSON deliberately omits the private storage path.
#[derive(Serialize, sqlx::FromRow)]
pub struct Attachment {
    /// Attachment ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    #[serde(skip_serializing)]
    path: String,
    /// Client filename extension.
    pub extension: String,
    /// Owning page.
    pub uploaded_to: u64,
    /// Whether the path is an external link instead of a stored object.
    pub external: bool,
    /// Order within the owning page.
    pub order: i32,
    /// Uploading user.
    pub created_by: Option<u32>,
    updated_by: Option<u32>,
    #[serde(serialize_with = "crate::db::serialize_legacy_timestamp")]
    created_at: Option<time::OffsetDateTime>,
    #[serde(serialize_with = "crate::db::serialize_legacy_timestamp")]
    updated_at: Option<time::OffsetDateTime>,
}
crate::db::row_projection!(Attachment {
    id,
    name,
    path,
    extension,
    uploaded_to,
    external,
    order,
    created_by,
    updated_by,
    created_at,
    updated_at,
});

impl Attachment {
    /// Returns a sanitized external link for editing, or `None` for files or unsafe old data.
    pub fn external_url(&self) -> Option<String> {
        self.external.then(|| safe_link(&self.path).ok()).flatten()
    }

    /// Returns the original URL text only if it passes the safe-link policy.
    pub fn api_link_content(&self) -> Option<&str> {
        self.external
            .then(|| safe_link(&self.path).ok().map(|_| self.path.trim()))
            .flatten()
    }

    /// Download name, retaining the original extension after an extensionless rename.
    pub fn file_name(&self) -> String {
        if self.extension.is_empty() || self.name.contains('.') {
            self.name.clone()
        } else {
            format!("{}.{}", self.name, self.extension)
        }
    }
}

/// A streamed request-owned attachment file.
pub struct AttachmentUpload {
    /// Filename supplied by the multipart part.
    pub name: String,
    /// Temporary file, positioned at offset zero.
    pub file: File,
    /// Exact length of the temporary file.
    pub len: u64,
}

/// Resolved result for GET or HEAD of a visible attachment.
pub enum AttachmentDownload {
    /// Redirect to a validated URL. No external fetch is made.
    Link(String),
    /// Send a file from private storage.
    File {
        /// Download filename.
        name: String,
        /// Opened object with representation metadata.
        object: StoredObject,
    },
}

/// Attachment operations sharing the BookStack page and permission model.
///
/// ```
/// # fn example(repo: &oxshelf_core::repository::Repository, disks: &oxshelf_core::media::MediaStorage) {
/// let _attachments = oxshelf_core::attachments::AttachmentService::new(repo, disks);
/// # }
/// ```
pub struct AttachmentService<'a> {
    repo: &'a Repository,
    disks: &'a MediaStorage,
    strict_hierarchy: bool,
    editor_draft_access: bool,
}

impl<'a> AttachmentService<'a> {
    /// Constructs the attachment service.
    pub fn new(repo: &'a Repository, disks: &'a MediaStorage) -> Self {
        Self {
            repo,
            disks,
            strict_hierarchy: false,
            editor_draft_access: false,
        }
    }

    /// Requires chapter visibility in addition to page, book and parent-page visibility
    /// while preserving legacy page-update authorization on writes.
    ///
    /// ```
    /// # fn example(service: oxshelf_core::attachments::AttachmentService<'_>) {
    /// let strict = service.with_strict_hierarchy();
    /// # }
    /// ```
    #[must_use]
    pub fn with_strict_hierarchy(mut self) -> Self {
        self.strict_hierarchy = true;
        self
    }

    /// Requires chapter visibility in addition to page, book and parent-page visibility
    /// and uses block-editor draft authorization for page-manager mutations.
    ///
    /// ```
    /// # fn example(service: oxshelf_core::attachments::AttachmentService<'_>) {
    /// let manager = service.for_page_manager();
    /// # }
    /// ```
    #[must_use]
    pub fn for_page_manager(mut self) -> Self {
        self.strict_hierarchy = true;
        self.editor_draft_access = true;
        self
    }

    async fn row(&self, db: &mut DbConn, id: u32, lock: bool) -> DomainResult<Attachment> {
        let table = self.repo.table("attachments");
        let suffix = if lock { " FOR UPDATE" } else { "" };
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} WHERE id=?{suffix}"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn page(&self, actor: &UserContext, id: u64, update: bool) -> DomainResult<Entity> {
        let mut db = self.repo.pool.begin_snapshot().await?;
        let page = self.page_on(&mut db, actor, id, update).await?;
        db.commit().await?;
        Ok(page)
    }

    /// Checks the owning page's Update action for attachment edit controls.
    pub async fn can_edit_page(&self, actor: &UserContext, page: u64) -> DomainResult<bool> {
        match self.page(actor, page, true).await {
            Ok(_) => Ok(true),
            Err(DomainError::Forbidden) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Returns whether the actor can update attachment metadata, independent of page permissions.
    pub fn can_update(&self, actor: &UserContext, row: &Attachment) -> bool {
        owns(
            actor,
            row.created_by,
            Permission::AttachmentUpdateOwn,
            Permission::AttachmentUpdateAll,
        )
    }

    /// Returns whether the actor has delete permission for the attachment.
    pub fn can_delete(&self, actor: &UserContext, row: &Attachment) -> bool {
        owns(
            actor,
            row.created_by,
            Permission::AttachmentDeleteOwn,
            Permission::AttachmentDeleteAll,
        )
    }

    /// Returns a visible page's ordered attachments.
    pub async fn list(&self, actor: &UserContext, page: u64) -> DomainResult<Vec<Attachment>> {
        self.page(actor, page, false).await?;
        self.for_authorized_page(page).await
    }

    /// Finds one attachment on the specified visible page.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::attachments::AttachmentService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let row = service.get_for_page(actor, 7, 42).await?;
    /// assert_eq!(row.uploaded_to, 7);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn get_for_page(&self, actor: &UserContext, page: u64, id: u32) -> DomainResult<Attachment> {
        let mut db = self.repo.pool.begin_snapshot().await?;
        self.page_on(&mut db, actor, page, false).await?;
        let row = self.row(&mut db, id, false).await?;
        if row.uploaded_to != page {
            return Err(DomainError::NotFound);
        }
        db.commit().await?;
        Ok(row)
    }

    /// Lists at most 50 attachments in display order, with a lookahead flag.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::attachments::AttachmentService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (rows, more) = service.list_page(actor, 7, 25, 0).await?;
    /// assert!(rows.len() <= 25);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_page(
        &self,
        actor: &UserContext,
        page: u64,
        limit: u32,
        offset: u64,
    ) -> DomainResult<(Vec<Attachment>, bool)> {
        let mut db = self.repo.pool.begin_snapshot().await?;
        self.page_on(&mut db, actor, page, false).await?;
        let table = self.repo.table("attachments");
        let limit = limit.clamp(1, 50);
        let mut rows: Vec<Attachment> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} WHERE uploaded_to=? ORDER BY \"order\",id LIMIT ? OFFSET ?"
        )))
        .bind(page)
        .bind(limit + 1)
        .bind(offset)
        .fetch_all(&mut *db)
        .await?;
        db.commit().await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        Ok((rows, more))
    }

    // The export tree has already checked the page, including its draft owner.
    pub(crate) async fn for_authorized_page(&self, page: u64) -> DomainResult<Vec<Attachment>> {
        let table = self.repo.table("attachments");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} WHERE uploaded_to=? ORDER BY \"order\",id"
        )))
        .bind(page)
        .fetch_all(&self.repo.pool)
        .await?)
    }

    /// Opens a visible attachment or resolves its external URL without fetching it.
    pub async fn download(&self, actor: &UserContext, id: u32) -> DomainResult<AttachmentDownload> {
        let row = self.row(&mut self.repo.pool.acquire().await?, id, false).await?;
        self.page(actor, row.uploaded_to, false).await?;
        if row.external {
            Ok(AttachmentDownload::Link(
                row.external_url().ok_or(DomainError::NotFound)?,
            ))
        } else {
            let object = self.disks.open(Disk::Attachment, &row.path).await?;
            Ok(AttachmentDownload::File {
                name: row.file_name(),
                object,
            })
        }
    }

    /// Gets metadata for the edit form after checking all edit permissions.
    pub async fn editable(&self, actor: &UserContext, id: u32) -> DomainResult<Attachment> {
        let row = self.row(&mut self.repo.pool.acquire().await?, id, false).await?;
        self.check_edit(actor, &row).await?;
        Ok(row)
    }

    async fn check_edit(&self, actor: &UserContext, row: &Attachment) -> DomainResult<()> {
        self.page(actor, row.uploaded_to, true).await?;
        if self.can_update(actor, row) {
            Ok(())
        } else {
            Err(DomainError::Forbidden)
        }
    }

    /// Uploads a new attachment using the private disk and BookStack key structure.
    pub async fn upload(
        &self,
        actor: &UserContext,
        page: u64,
        input: AttachmentUpload,
    ) -> DomainResult<Attachment> {
        actor.require(Permission::AttachmentCreateAll)?;
        self.page(actor, page, true).await?;
        let (name, ext, path) = self.store(input).await?;
        match self
            .insert_with_visibility(
                actor,
                page,
                &name,
                NewAttachment::File {
                    path: &path,
                    extension: &ext,
                },
                false,
            )
            .await
        {
            Ok(record) => Ok(record),
            Err(WriteOutcome::PreCommit(error)) => {
                self.cleanup_file(&path).await;
                Err(error)
            }
            Err(WriteOutcome::CommitUncertain(error)) => {
                self.clean_created_after_uncertain_commit(&[path]).await;
                Err(error)
            }
        }
    }

    /// Creates an external link attachment.
    pub async fn link(
        &self,
        actor: &UserContext,
        page: u64,
        name: &str,
        link: &str,
    ) -> DomainResult<Attachment> {
        actor.require(Permission::AttachmentCreateAll)?;
        self.page(actor, page, true).await?;
        let link = safe_link(link)?;
        self.insert_with_visibility(
            actor,
            page,
            name_field(name)?,
            NewAttachment::Link(link.as_str()),
            false,
        )
        .await
        .map_err(WriteOutcome::into_error)
    }

    async fn insert_with_visibility(
        &self,
        actor: &UserContext,
        page: u64,
        name: &str,
        content: NewAttachment<'_>,
        api_scope: bool,
    ) -> Result<Attachment, WriteOutcome> {
        let (path, extension, external) = match content {
            NewAttachment::Link(url) => (url, "", true),
            NewAttachment::File { path, extension } => (path, extension, false),
        };
        let mut tx = self.repo.begin_domain().await.map_err(WriteOutcome::pre)?;
        self.repo
            .lock_entity(&mut tx, EntityKey::new(page, EntityType::Page))
            .await
            .map_err(WriteOutcome::pre)?;
        let actor = &self.member_on(&mut tx, actor).await.map_err(WriteOutcome::pre)?;
        actor
            .require(Permission::AttachmentCreateAll)
            .map_err(WriteOutcome::pre)?;
        let table = self.repo.table("attachments");
        let order = crate::db::query_scalar::<Option<i32>>(AssertSqlSafe(format!(
            "SELECT MAX(\"order\") FROM {table} WHERE uploaded_to=?"
        )))
        .bind(page)
        .fetch_one(&mut *tx)
        .await
        .map_err(WriteOutcome::pre)?
        .unwrap_or(0i32);
        let order = order
            .checked_add(1)
            .ok_or(DomainError::Invalid("too many attachments on this page"))
            .map_err(WriteOutcome::pre)?;
        if api_scope {
            self.api_page_on(&mut tx, actor, page, true)
                .await
                .map_err(WriteOutcome::pre)?;
        } else {
            self.page_on(&mut tx, actor, page, true)
                .await
                .map_err(WriteOutcome::pre)?;
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(page, EntityType::Page))
            .await
            .map_err(WriteOutcome::pre)?;
        let result = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (name,path,extension,external,uploaded_to,created_by,updated_by,\"order\",created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        ))).bind(name).bind(path).bind(extension).bind(external).bind(page)
            .bind(actor.id()).bind(actor.id()).bind(order).insert_id(&mut *tx).await.map_err(WriteOutcome::pre)?;
        let row = self
            .row(&mut tx, result as u32, false)
            .await
            .map_err(WriteOutcome::pre)?;
        tx.commit().await.map_err(WriteOutcome::uncertain)?;
        Ok(row)
    }

    /// Replaces the content of an existing attachment, preserving the ID and sort order.
    /// BookStack's replace action requires update-own/all in addition to page Update.
    pub async fn replace(
        &self,
        actor: &UserContext,
        id: u32,
        input: AttachmentUpload,
    ) -> DomainResult<Attachment> {
        let mut tx = self.repo.begin_domain().await?;
        let row = self.row(&mut tx, id, true).await?;
        let actor = &self.member_on(&mut tx, actor).await?;
        self.page_on(&mut tx, actor, row.uploaded_to, true).await?;
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(row.uploaded_to, EntityType::Page))
            .await?;
        let (name, ext, path) = self.store(input).await?;
        let replacement = async {
            self.update_row(&mut tx, &row, actor, &name, Some((&path, &ext, false)))
                .await
                .map_err(WriteOutcome::pre)?;
            let out = self.row(&mut tx, id, false).await.map_err(WriteOutcome::pre)?;
            tx.commit().await.map_err(WriteOutcome::uncertain)?;
            Ok(out)
        }
        .await;
        match replacement {
            Ok(out) => {
                if !row.external {
                    self.disks.delete(Disk::Attachment, &row.path).await?;
                }
                Ok(out)
            }
            Err(WriteOutcome::PreCommit(error)) => {
                self.cleanup_file(&path).await;
                Err(error)
            }
            Err(WriteOutcome::CommitUncertain(error)) => {
                self.clean_created_after_uncertain_commit(&[path]).await;
                Err(error)
            }
        }
    }

    /// Updates display details or converts the attachment into an external link.
    pub async fn update(
        &self,
        actor: &UserContext,
        id: u32,
        name: &str,
        link: Option<&str>,
    ) -> DomainResult<Attachment> {
        self.update_scoped(actor, None, id, name, link).await
    }

    /// Updates metadata only if the attachment still belongs to the expected editable page.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::attachments::AttachmentService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// service.update_for_page(actor, 7, 42, "New name", None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_for_page(
        &self,
        actor: &UserContext,
        page: u64,
        id: u32,
        name: &str,
        link: Option<&str>,
    ) -> DomainResult<Attachment> {
        self.update_scoped(actor, Some(page), id, name, link).await
    }

    async fn update_scoped(
        &self,
        actor: &UserContext,
        expected_page: Option<u64>,
        id: u32,
        name: &str,
        link: Option<&str>,
    ) -> DomainResult<Attachment> {
        let name = name_field(name)?;
        let link = link.map(safe_link).transpose()?;
        let mut tx = self.repo.begin_domain().await?;
        let row = self.row(&mut tx, id, true).await?;
        let actor = &self.member_on(&mut tx, actor).await?;
        if expected_page.is_some_and(|page| page != row.uploaded_to) {
            return Err(DomainError::NotFound);
        }
        if expected_page.is_some() {
            self.repo
                .block_editor_page_on(&mut tx, actor, row.uploaded_to)
                .await?;
        } else {
            self.page_on(&mut tx, actor, row.uploaded_to, true).await?;
        }
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(row.uploaded_to, EntityType::Page))
            .await?;
        self.update_row(
            &mut tx,
            &row,
            actor,
            name,
            link.as_ref().map(|link| (link.as_str(), "", true)),
        )
        .await?;
        let out = self.row(&mut tx, id, false).await?;
        tx.commit().await?;
        if link.is_some() && !row.external {
            self.disks.delete(Disk::Attachment, &row.path).await?;
        }
        Ok(out)
    }

    async fn update_row(
        &self,
        db: &mut DbConn,
        row: &Attachment,
        actor: &UserContext,
        name: &str,
        replacement: Option<(&str, &str, bool)>,
    ) -> DomainResult<()> {
        let (path, ext, external) = replacement.unwrap_or((&row.path, &row.extension, row.external));
        let table = self.repo.table("attachments");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,path=?,extension=?,external=?,updated_by=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
        )))
        .bind(name)
        .bind(path)
        .bind(ext)
        .bind(external)
        .bind(actor.id())
        .bind(row.id)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    /// Changes attachment ordering atomically. All supplied entries must be on
    /// the specified page and editable by the actor.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::attachments::AttachmentService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// service.sort(actor, 7, &[2, 1]).await
    /// # }
    /// ```
    pub async fn sort(&self, actor: &UserContext, page: u64, order: &[u32]) -> DomainResult<()> {
        if order.len() > 4096 || order.is_empty() || order.iter().collect::<HashSet<_>>().len() != order.len()
        {
            return Err(DomainError::Invalid("invalid attachment order"));
        }
        let table = self.repo.table("attachments");
        let mut tx = self.repo.begin_domain().await?;
        self.repo
            .lock_entity(&mut tx, EntityKey::new(page, EntityType::Page))
            .await?;
        let actor = &self.member_on(&mut tx, actor).await?;
        self.page_on(&mut tx, actor, page, true).await?;
        for &id in order {
            let row = self.row(&mut tx, id, true).await?;
            let actor = &self.member_on(&mut tx, actor).await?;
            if row.uploaded_to != page {
                return Err(DomainError::NotFound);
            }
            if !self.can_update(actor, &row) {
                return Err(DomainError::Forbidden);
            }
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(page, EntityType::Page))
            .await?;
        for (position, id) in order.iter().copied().enumerate() {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET \"order\"=? WHERE id=?"
            )))
            .bind(position as i32)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Deletes an attachment visible to the actor, checking delete-own/all separately.
    pub async fn delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        self.delete_scoped(actor, None, id).await
    }

    /// Deletes the attachment only if it still belongs to the expected editable page.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::attachments::AttachmentService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// service.delete_for_page(actor, 7, 42).await
    /// # }
    /// ```
    pub async fn delete_for_page(&self, actor: &UserContext, page: u64, id: u32) -> DomainResult<()> {
        self.delete_scoped(actor, Some(page), id).await
    }

    async fn delete_scoped(
        &self,
        actor: &UserContext,
        expected_page: Option<u64>,
        id: u32,
    ) -> DomainResult<()> {
        let mut tx = self.repo.begin_domain().await?;
        let row = self.row(&mut tx, id, true).await?;
        let actor = &self.member_on(&mut tx, actor).await?;
        if expected_page.is_some_and(|page| page != row.uploaded_to) {
            return Err(DomainError::NotFound);
        }
        if expected_page.is_some() {
            self.repo
                .block_editor_page_on(&mut tx, actor, row.uploaded_to)
                .await?;
        } else {
            self.page_on(&mut tx, actor, row.uploaded_to, false).await?;
        }
        if !self.can_delete(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(row.uploaded_to, EntityType::Page))
            .await?;
        let table = self.repo.table("attachments");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if !row.external {
            self.disks.delete(Disk::Attachment, &row.path).await?;
        }
        Ok(())
    }

    /// Finds an attachment on a visible page, including its creator's own draft.
    pub async fn api_visible(&self, actor: &UserContext, id: u32) -> DomainResult<Attachment> {
        let mut db = self.repo.pool.acquire().await?;
        let row = self.row(&mut db, id, false).await?;
        self.api_page_on(&mut db, actor, row.uploaded_to, false).await?;
        Ok(row)
    }

    /// Deletes an attachment via the REST API using page-level visibility and delete permissions.
    pub async fn api_delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        let mut tx = self.repo.begin_domain().await?;
        let row = self.row(&mut tx, id, true).await?;
        let actor = &self.member_on(&mut tx, actor).await?;
        self.api_page_on(&mut tx, actor, row.uploaded_to, false).await?;
        if !self.can_delete(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(row.uploaded_to, EntityType::Page))
            .await?;
        let table = self.repo.table("attachments");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if !row.external {
            self.cleanup_file(&row.path).await;
        }
        Ok(())
    }

    /// Opens the already authorized attachment representation. External URLs are never fetched.
    pub async fn api_object(&self, row: &Attachment) -> DomainResult<StoredObject> {
        if row.external {
            return Err(DomainError::NotFound);
        }
        self.disks.open(Disk::Attachment, &row.path).await
    }

    /// Creates a file or link using the final display name without requiring attachment-update permission.
    pub async fn api_create(
        &self,
        actor: &UserContext,
        page: u64,
        name: &str,
        link: Option<&str>,
        upload: Option<AttachmentUpload>,
    ) -> DomainResult<Attachment> {
        actor.require(Permission::AttachmentCreateAll)?;
        let mut db = self.repo.pool.acquire().await?;
        self.api_page_on(&mut db, actor, page, true).await?;
        drop(db);
        let name = name_field(name)?;
        if let Some(link) = link {
            safe_link(link)?;
            return self
                .insert_with_visibility(actor, page, name, NewAttachment::Link(link.trim()), true)
                .await
                .map_err(WriteOutcome::into_error);
        }
        let upload = upload.ok_or(DomainError::Invalid("attachment file is required"))?;
        let (_, ext, path) = self.store(upload).await?;
        match self
            .insert_with_visibility(
                actor,
                page,
                name,
                NewAttachment::File {
                    path: &path,
                    extension: &ext,
                },
                true,
            )
            .await
        {
            Ok(row) => Ok(row),
            Err(WriteOutcome::PreCommit(error)) => {
                self.cleanup_file(&path).await;
                Err(error)
            }
            Err(WriteOutcome::CommitUncertain(error)) => {
                self.clean_created_after_uncertain_commit(&[path]).await;
                Err(error)
            }
        }
    }

    /// Updates display name, owning page and representation atomically.
    pub async fn api_update(
        &self,
        actor: &UserContext,
        id: u32,
        page: Option<u64>,
        name: Option<&str>,
        link: Option<&str>,
        upload: Option<AttachmentUpload>,
    ) -> DomainResult<Attachment> {
        let name = name.map(name_field).transpose()?;
        if let Some(link) = link {
            safe_link(link)?;
        }
        let link = link.map(str::trim);
        let mut tx = self.repo.begin_domain().await?;
        let row = self.row(&mut tx, id, true).await?;
        let actor = &self.member_on(&mut tx, actor).await?;
        self.api_page_on(&mut tx, actor, row.uploaded_to, true).await?;
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        let page = page.unwrap_or(row.uploaded_to);
        if page != row.uploaded_to {
            self.api_page_on(&mut tx, actor, page, true).await?;
        }
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(row.uploaded_to, EntityType::Page))
            .await?;
        self.repo
            .require_mirror_editable(&mut tx, EntityKey::new(page, EntityType::Page))
            .await?;
        let stored = match upload.filter(|_| link.is_none()) {
            Some(upload) => Some(self.store(upload).await?),
            None => None,
        };
        let replacement = link.map(|link| (link, "", true)).or_else(|| {
            stored
                .as_ref()
                .map(|(_, ext, path)| (path.as_str(), ext.as_str(), false))
        });
        let result = async {
            let name = name
                .or_else(|| stored.as_ref().map(|(name, _, _)| name.as_str()))
                .unwrap_or(&row.name);
            self.update_row(&mut tx, &row, actor, name, replacement)
                .await
                .map_err(WriteOutcome::pre)?;
            if page != row.uploaded_to {
                let table = self.repo.table("attachments");
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET uploaded_to=? WHERE id=?"
                )))
                .bind(page)
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(WriteOutcome::pre)?;
            }
            let updated = self.row(&mut tx, id, false).await.map_err(WriteOutcome::pre)?;
            tx.commit().await.map_err(WriteOutcome::uncertain)?;
            Ok(updated)
        }
        .await;
        match result {
            Ok(updated) => {
                if replacement.is_some() && !row.external {
                    self.cleanup_file(&row.path).await;
                }
                Ok(updated)
            }
            Err(WriteOutcome::PreCommit(error)) => {
                if let Some((_, _, path)) = stored {
                    self.cleanup_file(&path).await;
                }
                Err(error)
            }
            Err(WriteOutcome::CommitUncertain(error)) => {
                if let Some((_, _, path)) = stored {
                    self.clean_created_after_uncertain_commit(&[path]).await;
                }
                Err(error)
            }
        }
    }

    /// Reconciles newly created attachment objects after an uncertain commit by checking
    /// DB ownership on a fresh connection under the domain lock before deleting anything.
    pub(crate) async fn clean_created_after_uncertain_commit(&self, created: &[String]) {
        if created.is_empty() {
            return;
        }
        let Ok(mut tx) = self.repo.pool.begin_write().await else {
            log::warn!(
                "Retaining newly created attachment objects after uncertain commit: database unavailable"
            );
            return;
        };
        if let Err(error) = self.repo.lock_domain(&mut tx).await {
            log::warn!("Retaining newly created attachment objects after uncertain commit: {error}");
            return;
        }
        let table = self.repo.table("attachments");
        for path in created {
            let owned = crate::db::query_scalar::<i64>(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE external=? AND path=?"
            )))
            .bind(false)
            .bind(path)
            .fetch_one(&mut *tx)
            .await;
            match owned {
                Ok(0) => self.cleanup_file(path).await,
                Ok(_) => {}
                Err(error) => {
                    log::warn!(
                        "Retaining newly created attachment object after reconciliation error: {error}"
                    );
                }
            }
        }
    }

    async fn cleanup_file(&self, path: &str) {
        if let Err(error) = self.disks.delete(Disk::Attachment, path).await {
            log::warn!("Failed to clean up attachment object: {error}");
        }
    }

    async fn member_on(&self, db: &mut DbConn, actor: &UserContext) -> DomainResult<UserContext> {
        let actor = self.repo.user_context_on(db, actor.id()).await?;
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        Ok(actor)
    }

    async fn page_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        update: bool,
    ) -> DomainResult<Entity> {
        if self.editor_draft_access && update {
            return Ok(self.repo.block_editor_page_on(db, actor, id).await?.entity);
        }
        let page = self
            .repo
            .visible_media_page_scoped_on(db, actor, id, self.strict_hierarchy)
            .await?;
        if update {
            PermissionApplicator::new(self.repo, actor)
                .require(db, &page, Permission::Update)
                .await?;
        }
        Ok(page)
    }

    async fn api_page_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        update: bool,
    ) -> DomainResult<()> {
        let page = self.repo.visible_api_media_page_on(db, actor, id).await?;
        let access = PermissionApplicator::new(self.repo, actor);
        if update {
            access.require(db, &page, Permission::Update).await?;
        }
        Ok(())
    }

    pub(crate) async fn create_imported_on(
        &self,
        db: &mut crate::db::DbConn,
        actor: &UserContext,
        (page, order): (u64, u32),
        (name, link, file): ImportedAttachment<'_>,
        created: &mut Vec<String>,
    ) -> DomainResult<u32> {
        let name = name.trim();
        crate::entities::validate_name(name)?;
        if name.chars().any(char::is_control) {
            return Err(DomainError::Invalid("invalid attachment name"));
        }
        let (path, extension, external) = if let Some((filename, bytes)) = file {
            let extension = name_field(filename)?.rsplit_once('.').map_or("", |(_, ext)| ext);
            if extension.chars().count() > 20 {
                return Err(DomainError::Invalid("attachment filename extension is too long"));
            }
            let path = format!("{}/{}", upload_folder("uploads/files", true), nonce(24));
            let size = bytes.len() as u64;
            if !self
                .disks
                .write(
                    Disk::Attachment,
                    &path,
                    std::io::Cursor::new(bytes),
                    size,
                    "application/octet-stream",
                    true,
                )
                .await?
            {
                return Err(DomainError::Storage);
            }
            created.push(path.clone());
            (path, extension, false)
        } else {
            (safe_link(link.unwrap_or_default())?, "", true)
        };
        let table = self.repo.table("attachments");
        let row = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (name,path,extension,external,uploaded_to,created_by,updated_by,\"order\",created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(name).bind(path).bind(extension).bind(external).bind(page)
        .bind(actor.id()).bind(actor.id()).bind(order).insert_id(&mut *db).await?;
        Ok(row as u32)
    }

    async fn store(&self, input: AttachmentUpload) -> DomainResult<(String, String, String)> {
        let name = name_field(&input.name)?.to_owned();
        let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
        if ext.chars().count() > 20 {
            return Err(DomainError::Invalid("attachment filename extension is too long"));
        }
        let nonce = nonce(16);
        let suffix: String = ext
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || matches!(ch, '-' | '_') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let suffix = if suffix.is_empty() {
            String::new()
        } else {
            format!("-{suffix}")
        };
        let path = format!("{}/{}{}", upload_folder("uploads/files", true), nonce, suffix);
        self.disks
            .put(
                Disk::Attachment,
                &path,
                input.file,
                input.len,
                "application/octet-stream",
            )
            .await?;
        let ext = ext.to_owned();
        Ok((name, ext, path))
    }
}

pub(crate) type ImportedAttachment<'a> = (&'a str, Option<&'a str>, Option<(&'a str, Vec<u8>)>);

enum NewAttachment<'a> {
    Link(&'a str),
    File { path: &'a str, extension: &'a str },
}

enum WriteOutcome {
    PreCommit(DomainError),
    CommitUncertain(DomainError),
}

impl WriteOutcome {
    fn pre(error: impl Into<DomainError>) -> Self {
        Self::PreCommit(error.into())
    }

    fn uncertain(error: impl Into<DomainError>) -> Self {
        Self::CommitUncertain(error.into())
    }

    fn into_error(self) -> DomainError {
        match self {
            Self::PreCommit(error) | Self::CommitUncertain(error) => error,
        }
    }
}

fn name_field(value: &str) -> DomainResult<&str> {
    let value = value.trim();
    if value.is_empty()
        || value.chars().count() > 191
        || value.chars().any(char::is_control)
        || value.contains(['/', '\\'])
    {
        return Err(DomainError::Invalid("invalid attachment name"));
    }
    Ok(value)
}

pub(crate) fn safe_link(value: &str) -> DomainResult<String> {
    let invalid = DomainError::Invalid("invalid attachment link");
    let clean = value.trim();
    if clean.is_empty()
        || value.len() > 2000
        || value.contains('\\')
        || value.chars().any(char::is_control)
        || clean.starts_with("///")
    {
        return Err(invalid);
    }
    if clean.starts_with("//") {
        let url = Url::parse(&format!("https:{clean}"))
            .map_err(|_| DomainError::Invalid("invalid attachment link"))?;
        if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
            return Err(invalid);
        }
        return Ok(url.into());
    }
    let Some((scheme, _)) = clean.split_once(':') else {
        return Ok(clean.to_owned());
    };
    if !scheme.bytes().all(|c| c.is_ascii_alphabetic()) {
        return Err(invalid);
    }
    let url = Url::parse(clean).map_err(|_| DomainError::Invalid("invalid attachment link"))?;
    if !matches!(
        url.scheme(),
        "http" | "https" | "mailto" | "tel" | "sftp" | "ftp" | "nntp" | "news"
    ) || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid);
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_cannot_use_active_schemes_or_bypass_the_parser() {
        for url in [
            "javascript:alert(1)",
            "vbscript:bad",
            "data:text/html,hi",
            "file:///etc/hosts",
            "javas\tcript:bad",
            "https:\\evil.test",
            "///example.test/manual.pdf",
            "//user@evil.test/manual.pdf",
            "https://user@evil.test",
        ] {
            assert!(safe_link(url).is_err(), "{url:?}");
        }
        assert!(safe_link("https://example.test/a?b=c#d").is_ok());
        assert_eq!(
            safe_link("//example.test/manual.pdf").ok().as_deref(),
            Some("https://example.test/manual.pdf")
        );
    }
}
