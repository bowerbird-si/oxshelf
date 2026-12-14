use crate::db::QueryBuilder;
use serde::Serialize;
use serde_json::Value;
use sqlx::{AssertSqlSafe, FromRow};

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::OxShelfConfig,
    jobs::JobQueue,
    listing::{ListingPage, ListingQuery, ListingSpec},
    media::{
        MediaStorage,
        storage::{Disk, nonce},
    },
    models::EntityKey,
    permissions::Permission,
    repository::Repository,
};

use super::{ZipExportReader, ZipValidationErrors};

/// A pending ZIP upload, using the BookStack import representation.
///
/// ```
/// use oxshelf_core::exports::Import;
/// let _: Option<Import> = None;
/// ```
#[derive(Debug, Serialize, FromRow)]
pub struct Import {
    /// Pending import ID.
    pub id: u32,
    /// Name of the root item.
    pub name: String,
    /// Original archive size in bytes.
    pub size: i32,
    /// Root entity type.
    pub r#type: String,
    /// Private upload storage key.
    pub path: String,
    /// Uploader ID.
    pub created_by: Option<u32>,
    /// Upload timestamp.
    #[serde(serialize_with = "serialize_date")]
    pub created_at: Option<time::OffsetDateTime>,
    /// Last modification timestamp.
    #[serde(serialize_with = "serialize_date")]
    pub updated_at: Option<time::OffsetDateTime>,
    #[serde(skip)]
    metadata: String,
}
crate::db::row_projection!(Import {
    r#type => (rename = "type"),
    id,
    name,
    size,
    path,
    created_by,
    created_at,
    updated_at,
    metadata,
});

fn serialize_date<S: serde::Serializer>(
    value: &Option<time::OffsetDateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.map(crate::api_content::api_timestamp).serialize(serializer)
}

impl Import {
    /// Decodes the root metadata with page bodies and private attachment details omitted.
    pub fn details(&self) -> DomainResult<Value> {
        serde_json::from_str(&self.metadata).map_err(|_| DomainError::Storage)
    }
}

/// A failure to validate or store a pending ZIP.
///
/// ```
/// use oxshelf_core::{DomainError, exports::ImportUploadError};
/// assert!(matches!(ImportUploadError::from(DomainError::Forbidden), ImportUploadError::Domain(_)));
/// ```
#[derive(Debug, thiserror::Error)]
pub enum ImportUploadError {
    /// Validation errors keyed by archive field.
    #[error(transparent)]
    Validation(#[from] ZipValidationErrors),
    /// Persistence or permissions error.
    #[error(transparent)]
    Domain(#[from] DomainError),
}

/// Result of a successful import, independent of the creator's read permissions.
///
/// ```
/// use oxshelf_core::exports::ImportedEntity;
/// let _: Option<ImportedEntity> = None;
/// ```
pub struct ImportedEntity {
    /// Mounted canonical path to the imported root.
    pub path: String,
    /// BookStack entity attributes, without expanded relations.
    pub attributes: Value,
}

/// Persistence for private pending BookStack imports.
///
/// ```
/// use oxshelf_core::exports::ImportRepo;
/// let _: Option<ImportRepo<'_>> = None;
/// ```
pub struct ImportRepo<'a> {
    repo: &'a Repository,
    storage: &'a MediaStorage,
    upload_limit: u64,
}

impl<'a> ImportRepo<'a> {
    /// Uses an existing repository, storage root and upload size limit.
    pub fn new(repo: &'a Repository, storage: &'a MediaStorage, upload_limit: u64) -> Self {
        Self {
            repo,
            storage,
            upload_limit,
        }
    }

    /// Lists pending imports, scoped to the uploader unless they can manage settings.
    pub async fn list(&self, actor: &UserContext) -> DomainResult<Vec<Import>> {
        ensure_import(actor)?;
        let table = self.repo.table("imports");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,name,size,type,path,created_by,created_at,updated_at,metadata FROM {table}
             WHERE (? OR created_by=?) ORDER BY id DESC"
        )))
        .bind(actor.has(Permission::SettingsManage))
        .bind(actor.id())
        .fetch_all(&self.repo.pool)
        .await?)
    }

    /// Lists a filtered, sorted and paginated set of visible pending imports.
    pub async fn list_api<'q>(
        &self,
        actor: &UserContext,
        config: &OxShelfConfig,
        parameters: impl IntoIterator<Item = (&'q str, &'q str)>,
    ) -> DomainResult<ListingPage<Import>> {
        ensure_import(actor)?;
        let spec = ListingSpec {
            fields: &[
                ("id", "i.id"),
                ("name", "i.name"),
                ("size", "i.size"),
                ("type", "i.type"),
                ("created_by", "i.created_by"),
                ("created_at", "i.created_at"),
                ("updated_at", "i.updated_at"),
            ],
            filterable_fields: None,
        };
        let listing = ListingQuery::parse(config, &spec, parameters);
        let table = self.repo.table("imports");
        let query = |select: &str| {
            let mut query = QueryBuilder::new(format!("SELECT {select} FROM {table} i WHERE ("));
            query
                .push_bind(actor.has(Permission::SettingsManage))
                .push(" OR i.created_by=")
                .push_bind(actor.id())
                .push(")");
            listing.push_filters_for(&mut query, self.repo.kind());
            query
        };
        let total: i64 = query("COUNT(*)")
            .build_query_scalar()
            .fetch_one(&self.repo.pool)
            .await?;
        let mut rows =
            query("i.id,i.name,i.size,i.type,i.path,i.created_by,i.created_at,i.updated_at,i.metadata");
        listing.push_page(&mut rows);
        let data = rows.build_query_as().fetch_all(&self.repo.pool).await?;
        Ok(ListingPage {
            data,
            total: total.max(0) as u64,
        })
    }

    /// Reads a visible pending import.
    pub async fn find(&self, actor: &UserContext, id: u32) -> DomainResult<Import> {
        ensure_import(actor)?;
        let table = self.repo.table("imports");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,name,size,type,path,created_by,created_at,updated_at,metadata FROM {table}
             WHERE id=? AND (? OR created_by=?)"
        )))
        .bind(id)
        .bind(actor.has(Permission::SettingsManage))
        .bind(actor.id())
        .fetch_optional(&self.repo.pool)
        .await?
        .ok_or(DomainError::NotFound)
    }

    /// Validates and stages a ZIP for later execution.
    pub async fn store(&self, actor: &UserContext, bytes: Vec<u8>) -> Result<Import, ImportUploadError> {
        ensure_import(actor)?;
        let limit = self.upload_limit;
        let (bytes, model) = tokio::task::spawn_blocking(move || {
            ZipExportReader::validate(&bytes, limit).map(|archive| (bytes, archive.data))
        })
        .await
        .map_err(|_| DomainError::Storage)??;
        let size = bytes.len() as u64;
        self.stage(actor, std::io::Cursor::new(bytes), size, model).await
    }

    /// Validates and stages a request-owned temporary upload without buffering the ZIP.
    pub async fn store_file(
        &self,
        actor: &UserContext,
        file: tokio::fs::File,
    ) -> Result<Import, ImportUploadError> {
        use tokio::io::AsyncSeekExt;
        ensure_import(actor)?;
        let mut file = file;
        let size = file.metadata().await.map_err(|_| DomainError::Storage)?.len();
        let limit = self.upload_limit;
        let mut std_file = file.into_std().await;
        let (std_file, model) = tokio::task::spawn_blocking(move || {
            ZipExportReader::validate_reader(&mut std_file, size, limit)
                .map(|archive| (std_file, archive.data))
        })
        .await
        .map_err(|_| DomainError::Storage)??;
        file = tokio::fs::File::from_std(std_file);
        file.rewind().await.map_err(|_| DomainError::Storage)?;
        self.stage(actor, file, size, model).await
    }

    async fn stage<R>(
        &self,
        actor: &UserContext,
        source: R,
        size: u64,
        mut model: super::ZipExportEnvelope,
    ) -> Result<Import, ImportUploadError>
    where
        R: tokio::io::AsyncRead + tokio::io::AsyncSeek + Unpin + Send + Sync + 'static,
    {
        model.metadata_only();
        let (kind, name, metadata) = if let Some(book) = model.book {
            ("book", book.name.clone(), serde_json::to_string(&book))
        } else if let Some(chapter) = model.chapter {
            ("chapter", chapter.name.clone(), serde_json::to_string(&chapter))
        } else if let Some(page) = model.page {
            ("page", page.name.clone(), serde_json::to_string(&page))
        } else {
            return Err(DomainError::Invalid("invalid import root").into());
        };
        let name: String = name.chars().take(191).collect();
        let metadata = metadata.map_err(|_| DomainError::Storage)?;
        let path = format!("uploads/files/imports/{}.zip", nonce(32));
        let size = i32::try_from(size)
            .map_err(|_| super::zip_import::error("format", "validation.zip_file_size"))?;
        if !self
            .storage
            .write(Disk::Import, &path, source, size as u64, "application/zip", true)
            .await?
        {
            return Err(DomainError::Storage.into());
        }
        let table = self.repo.table("imports");
        enum StoreOutcome {
            PreCommit(DomainError),
            CommitUncertain(DomainError),
        }
        let result = async {
            let mut tx = self
                .repo
                .pool
                .begin_write()
                .await
                .map_err(|e| StoreOutcome::PreCommit(e.into()))?;
            let inserted = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (name,size,type,path,metadata,created_by,created_at,updated_at)
             VALUES (?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(&name)
            .bind(size)
            .bind(kind)
            .bind(&path)
            .bind(metadata)
            .bind(actor.id())
            .insert_id(&mut *tx)
            .await
            .map_err(|e| StoreOutcome::PreCommit(e.into()))?;
            let id = inserted as u32;
            let event = self
                .audit(&mut tx, actor, "import_create", id, &name)
                .await
                .map_err(|e| StoreOutcome::PreCommit(e.into()))?;
            self.repo
                .commit_with_activities(tx, [&event])
                .await
                .map_err(StoreOutcome::CommitUncertain)?;
            Ok::<_, StoreOutcome>(id)
        }
        .await;
        let id = match result {
            Ok(id) => id,
            Err(StoreOutcome::PreCommit(error)) => {
                let _ = self.storage.delete(Disk::Import, &path).await;
                return Err(error.into());
            }
            Err(StoreOutcome::CommitUncertain(error)) => {
                self.reconcile_import_after_uncertain_commit(&path).await;
                return Err(error.into());
            }
        };
        Ok(self.find(actor, id).await?)
    }

    /// Revalidates and imports a pending ZIP in a single content transaction.
    pub async fn run(
        &self,
        actor: &UserContext,
        id: u32,
        parent: Option<EntityKey>,
        config: &OxShelfConfig,
    ) -> Result<ImportedEntity, ImportUploadError> {
        use tokio::io::AsyncReadExt;
        ensure_import(actor)?;
        let mut tx = self.repo.pool.begin_write().await.map_err(DomainError::from)?;
        self.repo.lock_domain(&mut tx).await.map_err(DomainError::from)?;
        let table = self.repo.table("imports");
        let (path, name): (String, String) = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT path,name FROM {table} WHERE id=? AND (? OR created_by=?) FOR UPDATE"
        )))
        .bind(id)
        .bind(actor.has(Permission::SettingsManage))
        .bind(actor.id())
        .fetch_optional(&mut *tx)
        .await
        .map_err(DomainError::from)?
        .ok_or(DomainError::NotFound)?;
        let limit = self.upload_limit;
        let object = self.storage.open(Disk::Import, &path).await?;
        if object.metadata().len > limit {
            return Err(super::zip_import::error("format", "validation.zip_file_size").into());
        }
        let file = tempfile::tempfile().map_err(|_| DomainError::Storage)?;
        let mut file = tokio::fs::File::from_std(file);
        let len = tokio::io::copy(
            &mut object.reader(None).await?.take(limit.saturating_add(1)),
            &mut file,
        )
        .await
        .map_err(|_| DomainError::Storage)?;
        let file = file.into_std().await;
        let archive = tokio::task::spawn_blocking(move || ZipExportReader::validate_reader(file, len, limit))
            .await
            .map_err(|_| DomainError::Storage)??;
        let mut runner = super::zip_run::ZipImportRunner {
            repo: self.repo,
            storage: self.storage,
            config,
            actor,
            archive: &archive,
            images: Vec::new(),
            attachments: Vec::new(),
            activities: Vec::new(),
        };
        enum RunOutcome {
            PreCommit(DomainError),
            CommitUncertain(DomainError),
        }
        let result = async {
            let entity = runner
                .run(&mut tx, parent)
                .await
                .map_err(RunOutcome::PreCommit)?;
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(|e| RunOutcome::PreCommit(e.into()))?;
            let job = JobQueue::new(self.repo)
                .enqueue_import_cleanup_on(&mut tx, path.clone())
                .await
                .map_err(|e| RunOutcome::PreCommit(e.into()))?;
            runner.activities.push(
                self.audit(&mut tx, actor, "import_delete", id, &name)
                    .await
                    .map_err(|e| RunOutcome::PreCommit(e.into()))?,
            );
            runner.activities.push(
                self.audit(&mut tx, actor, "import_run", id, &name)
                    .await
                    .map_err(|e| RunOutcome::PreCommit(e.into()))?,
            );
            self.repo
                .commit_with_activities(tx, &runner.activities)
                .await
                .map_err(RunOutcome::CommitUncertain)?;
            Ok::<_, RunOutcome>((entity, job))
        }
        .await;
        match result {
            Ok((entity, job)) => {
                self.try_cleanup(job, &path).await;
                Ok(entity)
            }
            Err(RunOutcome::PreCommit(error)) => {
                crate::media::ImageService::new(self.repo, self.storage)
                    .clean_created(&runner.images)
                    .await;
                for path in &runner.attachments {
                    if let Err(cleanup) = self.storage.delete(Disk::Attachment, path).await {
                        log::warn!("Failed to clean up newly created attachment object: {cleanup}");
                    }
                }
                Err(error.into())
            }
            Err(RunOutcome::CommitUncertain(error)) => {
                crate::media::ImageService::new(self.repo, self.storage)
                    .clean_created_after_uncertain_commit(&runner.images)
                    .await;
                crate::attachments::AttachmentService::new(self.repo, self.storage)
                    .clean_created_after_uncertain_commit(&runner.attachments)
                    .await;
                Err(error.into())
            }
        }
    }

    async fn reconcile_import_after_uncertain_commit(&self, path: &str) {
        let Ok(mut tx) = self.repo.pool.begin_write().await else {
            log::warn!("Retaining staged import archive after uncertain commit: database unavailable");
            return;
        };
        if let Err(error) = self.repo.lock_domain(&mut tx).await {
            log::warn!("Retaining staged import archive after uncertain commit: {error}");
            return;
        }
        let table = self.repo.table("imports");
        match crate::db::query_scalar::<i64>(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {table} WHERE path=?"
        )))
        .bind(path)
        .fetch_one(&mut *tx)
        .await
        {
            Ok(0) => {
                let _ = self.storage.delete(Disk::Import, path).await;
            }
            Ok(_) => {}
            Err(error) => {
                log::warn!("Retaining staged import archive after reconciliation error: {error}");
            }
        }
    }

    /// Deletes a visible pending ZIP and its private stored object.
    pub async fn delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        ensure_import(actor)?;
        let table = self.repo.table("imports");
        let mut tx = self.repo.pool.begin_write().await?;
        let (path, name): (String, String) = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT path,name FROM {table} WHERE id=? AND (? OR created_by=?) FOR UPDATE"
        )))
        .bind(id)
        .bind(actor.has(Permission::SettingsManage))
        .bind(actor.id())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DomainError::NotFound)?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let job = JobQueue::new(self.repo)
            .enqueue_import_cleanup_on(&mut tx, path.clone())
            .await?;
        let event = self.audit(&mut tx, actor, "import_delete", id, &name).await?;
        self.repo.commit_with_activities(tx, [&event]).await?;
        self.try_cleanup(job, &path).await;
        Ok(())
    }
    async fn audit(
        &self,
        tx: &mut crate::db::DbConn,
        actor: &UserContext,
        event: &'static str,
        id: u32,
        name: &str,
    ) -> sqlx::Result<crate::activity::ActivityEvent> {
        self.repo
            .record_activity_on(
                tx,
                actor.id(),
                event,
                (u64::from(id), "import"),
                &format!("({id}) {name}"),
            )
            .await
    }

    async fn try_cleanup(&self, job: u64, path: &str) {
        if self.storage.delete(Disk::Import, path).await.is_ok()
            && let Err(error) = JobQueue::new(self.repo).finish_import_cleanup(job).await
        {
            log::warn!("Could not acknowledge import cleanup: {error}");
        }
    }
}

fn ensure_import(actor: &UserContext) -> DomainResult<()> {
    if actor.has(Permission::ContentImport) {
        Ok(())
    } else {
        Err(DomainError::Forbidden)
    }
}
