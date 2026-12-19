use std::io::Cursor;
use tokio::io::AsyncSeekExt;

use crate::db::{DbConn, QueryBuilder};
use serde::Serialize;
use sqlx::AssertSqlSafe;

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::StorageMode,
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};

use super::{
    MediaStorage, StoredObject,
    raster::{self, Raster},
    storage::{Disk, key, nonce, upload_folder},
};

const SELECT: &str =
    "r.id,r.name,r.path,r.url,r.type,r.uploaded_to,r.created_by,r.updated_by,r.created_at,r.updated_at";
const VARIANTS: [&str; 2] = ["thumbs-150-150", "scaled-1680-"];

// PostgreSQL and SQLite search literal substrings with explicit Unicode simple
// folds, independent of the database locale or availability of Unicode LOWER.
fn gallery_search_pattern(needle: &str) -> String {
    use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};

    let mut pattern = String::new();
    for letter in needle.chars() {
        let mut folded = ClassUnicode::new([ClassUnicodeRange::new(letter, letter)]);
        folded.case_fold_simple();
        if folded.ranges() == [ClassUnicodeRange::new(letter, letter)] {
            if ".^$*+?()[]{}|\\".contains(letter) {
                pattern.push('\\');
            }
            pattern.push(letter);
        } else {
            pattern.push('[');
            for range in folded.iter() {
                // All nontrivial simple folds are letters, not regex syntax.
                pattern.extend(range.start()..=range.end());
            }
            pattern.push(']');
        }
    }
    pattern
}

/// Images that can be created through the page editor.
#[derive(Clone, Copy)]
pub enum PageImageKind {
    /// An uploaded raster picture.
    Gallery,
    /// A draw.io document embedded in a PNG.
    Drawio,
}

impl PageImageKind {
    fn name(self) -> &'static str {
        match self {
            Self::Gallery => "gallery",
            Self::Drawio => "drawio",
        }
    }
}

/// BookStack's image record with optional derived thumbnail URLs.
#[derive(Serialize, sqlx::FromRow)]
pub struct ImageRecord {
    /// Image ID.
    pub id: u32,
    /// Original or edited name.
    pub name: String,
    /// Canonical storage path, relative to the application.
    pub path: String,
    /// Persisted public URL, which page HTML can reference.
    pub url: String,
    /// BookStack image type.
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    pub kind: String,
    /// ID of the owning entity, when applicable.
    pub uploaded_to: Option<u64>,
    /// Creating user, used for own-image permissions.
    pub created_by: Option<u32>,
    updated_by: Option<u32>,
    #[serde(serialize_with = "crate::db::serialize_legacy_timestamp")]
    created_at: Option<time::OffsetDateTime>,
    #[serde(serialize_with = "crate::db::serialize_legacy_timestamp")]
    updated_at: Option<time::OffsetDateTime>,
    #[sqlx(skip)]
    thumbs: Option<Thumbnails>,
}
crate::db::row_projection!(ImageRecord {
    id,
    name,
    path,
    url,
    kind => (rename = "type"),
    uploaded_to,
    created_by,
    updated_by,
    created_at,
    updated_at,
    thumbs => (skip),
});

#[derive(Serialize)]
struct Thumbnails {
    gallery: String,
    display: String,
}

/// A page of images, optionally filtered to the context page or its book.
pub struct GalleryFilter<'a> {
    /// One-based page of results.
    pub page: u32,
    /// Editor's page context, which must be visible if supplied.
    pub uploaded_to: Option<u64>,
    /// The `page`, `book`, `user` or unfiltered gallery selection.
    pub filter_type: Option<&'a str>,
    /// Name search substring.
    pub search: Option<&'a str>,
}

/// Authorized image response and sniffed raster MIME type.
pub struct ServedImage {
    /// Open image representation.
    pub object: StoredObject,
    /// MIME derived from stored bytes, not a request header or filename.
    pub mime: &'static str,
}

struct ImageBackup {
    file: tokio::fs::File,
    len: u64,
    mime: &'static str,
}

enum PathOwner {
    None,
    Unique(Box<ImageRecord>),
    Ambiguous,
}

/// Page-image operations and authorization for serving existing images.
///
/// ```
/// # fn example(repo: &oxshelf_core::repository::Repository, disks: &oxshelf_core::media::MediaStorage) {
/// let _images = oxshelf_core::media::ImageService::new(repo, disks);
/// # }
/// ```
pub struct ImageService<'a> {
    repo: &'a Repository,
    disks: &'a MediaStorage,
    strict_hierarchy: bool,
    editor_draft_access: bool,
}

/// A validated, resized avatar upload ready to attach to a user account.
pub struct PreparedAvatar {
    ext: &'static str,
    processed: raster::Processed,
}

/// A validated, resized system image (`app-logo` or `app-icon`) ready to store on disk.
pub struct PreparedSystemImage {
    name: String,
    ext: String,
    encoded: Vec<u8>,
    mime: &'static str,
}

impl<'a> ImageService<'a> {
    /// Constructs the image service for the given repository and configured disks.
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
    /// # fn example(service: oxshelf_core::media::ImageService<'_>) {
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
    /// # fn example(service: oxshelf_core::media::ImageService<'_>) {
    /// let manager = service.for_page_manager();
    /// # }
    /// ```
    #[must_use]
    pub fn for_page_manager(mut self) -> Self {
        self.strict_hierarchy = true;
        self.editor_draft_access = true;
        self
    }

    async fn row(&self, id: u32) -> DomainResult<ImageRecord> {
        self.row_on(&mut self.repo.pool.acquire().await?, id, false).await
    }

    async fn row_on(&self, db: &mut DbConn, id: u32, lock: bool) -> DomainResult<ImageRecord> {
        let table = self.repo.table("images");
        let lock = if lock { " FOR UPDATE" } else { "" };
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} r WHERE id=?{lock}"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn path_owner(&self, path: &str) -> DomainResult<PathOwner> {
        self.path_owner_on(&self.repo.pool, path).await
    }

    async fn path_owner_on(&self, db: impl crate::db::Execute + Send, path: &str) -> DomainResult<PathOwner> {
        let bare = path.strip_prefix('/').unwrap_or(path);
        let rooted = format!("/{bare}");
        let table = self.repo.table("images");
        let path_bytes = self.repo.kind().exact_text("r.path");
        // The BookStack schema uses a case/accent-insensitive collation.
        // Disk paths are byte-exact. Ambiguous metadata must not grant access.
        let mut rows: Vec<ImageRecord> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} r WHERE {path_bytes} IN (?,?) LIMIT 2"
        )))
        .bind(&rooted)
        .bind(bare)
        .fetch_all(db)
        .await?;
        Ok(match rows.len() {
            0 => PathOwner::None,
            1 => rows
                .pop()
                .map_or(PathOwner::None, |row| PathOwner::Unique(Box::new(row))),
            _ => PathOwner::Ambiguous,
        })
    }

    /// Enforces the secure-image matrix, then opens the requested original or thumbnail.
    pub async fn serve(&self, actor: Option<&UserContext>, path: &str) -> DomainResult<ServedImage> {
        let mut object = self.open_authorized(actor, path).await?;
        let mime = Raster::sniff(&object.prefix(32).await?)
            .ok_or(DomainError::NotFound)?
            .mime();
        Ok(ServedImage { object, mime })
    }

    pub(crate) async fn open_authorized(
        &self,
        actor: Option<&UserContext>,
        path: &str,
    ) -> DomainResult<StoredObject> {
        let image_key = key(Disk::Image, path)?;
        let mode = self.disks.mode(Disk::Image);
        let restricted = mode == StorageMode::LocalSecureRestricted;
        let system_path = image_key.starts_with("uploads/images/system/");
        let mut disk = if system_path {
            Disk::SystemImage
        } else {
            Disk::Image
        };
        if restricted {
            if actor.is_none() && !system_path {
                return Err(DomainError::Forbidden);
            }
            // A direct row owns these exact bytes, even when its path looks like a rendition.
            let image = match self.path_owner(image_key).await? {
                PathOwner::Unique(image) => image,
                PathOwner::Ambiguous => return Err(DomainError::NotFound),
                PathOwner::None => {
                    let original = original_path(image_key).ok_or(DomainError::NotFound)?;
                    match self.path_owner(&original).await? {
                        PathOwner::Unique(image) => image,
                        PathOwner::None | PathOwner::Ambiguous => return Err(DomainError::NotFound),
                    }
                }
            };
            match image.kind.as_str() {
                "system" => disk = Disk::SystemImage,
                "user" => disk = Disk::Image,
                kind => {
                    let entity = match kind {
                        "gallery" | "drawio" => EntityType::Page,
                        "cover_book" => EntityType::Book,
                        "cover_bookshelf" => EntityType::Shelf,
                        _ => return Err(DomainError::NotFound),
                    };
                    let actor = actor.ok_or(DomainError::Forbidden)?;
                    let id = image.uploaded_to.ok_or(DomainError::NotFound)?;
                    if entity == EntityType::Page {
                        let page = self
                            .repo
                            .visible_page(actor, id)
                            .await?
                            .ok_or(DomainError::NotFound)?;
                        if let Some(chapter) = page.entity.chapter_id.filter(|id| *id != 0)
                            && !self
                                .repo
                                .visible_entity(actor, EntityKey::new(chapter, EntityType::Chapter))
                                .await?
                                .is_some_and(|chapter| chapter.book_id == page.entity.book_id)
                        {
                            return Err(DomainError::NotFound);
                        }
                    } else {
                        self.repo
                            .visible_entity(actor, EntityKey::new(id, entity))
                            .await?
                            .ok_or(DomainError::NotFound)?;
                    }
                    disk = Disk::Image;
                }
            }
        }
        if actor.is_none()
            && matches!(
                self.disks.mode(disk),
                StorageMode::LocalSecure | StorageMode::LocalSecureRestricted
            )
        {
            return Err(DomainError::Forbidden);
        }
        self.disks.open(disk, image_key).await
    }

    /// Retrieves a gallery or draw.io record only if its page is visible.
    pub async fn visible(&self, actor: &UserContext, id: u32) -> DomainResult<ImageRecord> {
        let row = self.row(id).await?;
        self.owning_page(actor, &row).await?;
        Ok(row)
    }

    /// Returns an image's page using the same visibility rule as the media routes.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::media::ImageService<'_>, actor: &oxshelf_core::auth::UserContext, row: &oxshelf_core::media::ImageRecord) -> oxshelf_core::DomainResult<()> {
    /// let page = service.owning_page(actor, row).await?;
    /// println!("{}", page.name);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn owning_page(&self, actor: &UserContext, row: &ImageRecord) -> DomainResult<Entity> {
        if !matches!(row.kind.as_str(), "gallery" | "drawio") {
            return Err(DomainError::NotFound);
        }
        self.page(actor, row.uploaded_to.ok_or(DomainError::NotFound)?, false)
            .await
    }

    async fn page(&self, actor: &UserContext, id: u64, update: bool) -> DomainResult<Entity> {
        if update && self.editor_draft_access {
            let mut db = self.repo.pool.begin_snapshot().await?;
            let page = self.repo.block_editor_page_on(&mut db, actor, id).await?;
            db.commit().await?;
            return Ok(page.entity);
        }
        let page = self
            .repo
            .visible_media_page(actor, id, self.strict_hierarchy)
            .await?;
        if update
            && !PermissionApplicator::new(self.repo, actor)
                .check_ownable_user_access(&page, Permission::Update)
                .await?
        {
            return Err(DomainError::Forbidden);
        }
        Ok(page)
    }

    /// Returns visible images, with a sentinel indicating another page of results.
    /// A search matches a literal substring of the name. MySQL and MariaDB use
    /// the name column's collation, so `cafe` matches `Café` on the default schema.
    /// PostgreSQL and SQLite use accent-sensitive Unicode simple case folding.
    ///
    /// ```no_run
    /// # async fn example(images: &oxshelf_core::media::ImageService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (images, more) = images.list(actor, oxshelf_core::media::PageImageKind::Gallery, oxshelf_core::media::GalleryFilter { page: 1, uploaded_to: None, filter_type: None, search: Some("diagram") }).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list(
        &self,
        actor: &UserContext,
        kind: PageImageKind,
        filter: GalleryFilter<'_>,
    ) -> DomainResult<(Vec<ImageRecord>, bool)> {
        let page = match filter.uploaded_to {
            Some(id) => Some(self.page(actor, id, false).await?),
            None => None,
        };
        let size: u32 = match kind {
            PageImageKind::Gallery => 30,
            PageImageKind::Drawio => 24,
        };
        let offset = u64::from(filter.page.saturating_sub(1)) * u64::from(size);
        let table = self.repo.table("images");
        // PermissionApplicator expects the joined relation to expose r.page_id.
        let mut q = QueryBuilder::new(format!(
            "SELECT {SELECT} FROM (SELECT i.*,i.uploaded_to AS page_id FROM {table} i) r WHERE r.type="
        ));
        q.push_bind(kind.name());
        PermissionApplicator::new(self.repo, actor)
            .restrict_media_relation_sql(&mut q, self.strict_hierarchy);
        if let Some(page) = page {
            if filter.filter_type == Some("page") {
                q.push(" AND r.page_id=").push_bind(page.key.id);
            } else if let (Some("book"), Some(book)) = (filter.filter_type, page.book_id) {
                let entities = self.repo.table("entities");
                q.push(format!(
                    " AND r.page_id IN (SELECT id FROM {entities} WHERE type='page' AND book_id="
                ))
                .push_bind(book)
                .push(")");
            }
        }
        if filter.filter_type == Some("user") {
            q.push(" AND r.created_by=").push_bind(actor.id());
        }
        if let Some(search) = filter.search.filter(|s| !s.is_empty()) {
            use crate::db::DbKind;
            match self.repo.kind() {
                DbKind::MySql | DbKind::MariaDb => {
                    // LIKE honors accent insensitivity for substrings where
                    // INSTR and LOCATE fail (e.g. CAFE against Café).
                    let literal = search.replace('!', "!!").replace('%', "!%").replace('_', "!_");
                    q.push(" AND r.name LIKE ")
                        .push_bind(format!("%{literal}%"))
                        .push(" ESCAPE '!'");
                }
                kind @ (DbKind::Postgres | DbKind::Sqlite) => {
                    q.push(if kind == DbKind::Postgres {
                        r#" AND r.name COLLATE "C" ~ "#
                    } else {
                        " AND r.name REGEXP "
                    })
                    .push_bind(gallery_search_pattern(search));
                }
            }
        }
        q.push(" ORDER BY r.created_at")
            .push(self.repo.kind().desc())
            .push(",r.id DESC LIMIT ")
            .push_bind(size + 1)
            .push(" OFFSET ")
            .push_bind(offset);
        let mut rows: Vec<ImageRecord> = q.build_query_as().fetch_all(&self.repo.pool).await?;
        let more = rows.len() > size as usize;
        rows.truncate(size as usize);
        for row in &mut rows {
            self.add_thumbnails(row).await?;
        }
        Ok((rows, more))
    }

    /// Saves an editor upload, generating both gallery renditions on the selected disk.
    pub async fn create(
        &self,
        actor: &UserContext,
        kind: PageImageKind,
        page: u64,
        name: &str,
        data: Vec<u8>,
    ) -> DomainResult<ImageRecord> {
        self.create_named(actor, kind, page, name, data, None).await
    }

    /// Creates a page image with an optional display name distinct from its filename.
    ///
    /// For example, use `PageImageKind::Drawio`, filename `chart.png`, and name `Some("Chart")`.
    pub async fn create_named(
        &self,
        actor: &UserContext,
        kind: PageImageKind,
        page: u64,
        name: &str,
        data: Vec<u8>,
        display: Option<&str>,
    ) -> DomainResult<ImageRecord> {
        actor.require(Permission::ImageCreateAll)?;
        self.page(actor, page, true).await?;
        let name = display_name(name, 1)?;
        let display = display
            .map(|value| display_name(value, 1))
            .transpose()?
            .unwrap_or(name);
        let extension = extension(name);
        if matches!(kind, PageImageKind::Drawio) && extension != "png" {
            return Err(DomainError::Invalid("drawings must be PNG images"));
        }
        let processed = raster::process(data, &extension, self.image_limit(kind.name())).await?;
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let slug = slug(stem);
        let folder = upload_folder(&format!("/uploads/images/{}", kind.name()), false);
        let _mutation = self.disks.image_mutation.lock().await;
        // Every upload gets an unpredictable key, independently of other app processes.
        let path = format!("{folder}/{}-{slug}.{extension}", nonce(24));
        let url = self.disks.url(Disk::Image, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result = async {
            let mut tx = self.repo.begin_domain().await?;
            let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
            if actor.is_guest() && self.editor_draft_access {
                return Err(DomainError::Forbidden);
            }
            actor.require(Permission::ImageCreateAll)?;
            self.check_page_on(&mut tx, &actor, page, true).await?;
            self.repo.require_mirror_editable(&mut tx, EntityKey::new(page, EntityType::Page)).await?;
            self.create_files(&mut tx, &path, processed, &mut created).await?;
            let table = self.repo.table("images");
            let inserted = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) VALUES (?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(display).bind(&path).bind(url).bind(kind.name()).bind(page).bind(actor.id()).bind(actor.id())
            .insert_id(&mut *tx).await?;
            commit_attempted = true;
            tx.commit().await?;
            Ok((inserted as u32, actor))
        }.await;
        match result {
            Ok((id, actor)) => self.details(&actor, id).await,
            Err(error) => {
                if commit_attempted {
                    self.clean_created_reconciled_locked(Disk::Image, &created).await;
                } else {
                    self.clean_created(&created).await;
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn create_imported_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
        kind: PageImageKind,
        (name, extension, data): (&str, &str, Vec<u8>),
        created: &mut Vec<String>,
    ) -> DomainResult<(u32, String)> {
        let name = display_name(name, 1)?;
        if matches!(kind, PageImageKind::Drawio) && extension != "png" {
            return Err(DomainError::Invalid("drawings must be PNG images"));
        }
        let processed = raster::process(data, extension, self.image_limit(kind.name())).await?;
        let folder = upload_folder(&format!("/uploads/images/{}", kind.name()), false);
        let path = format!("{folder}/{}.{extension}", nonce(24));
        let url = self.disks.url(Disk::Image, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }
        self.create_files(db, &path, processed, created).await?;
        let table = self.repo.table("images");
        let inserted = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(name)
        .bind(&path)
        .bind(&url)
        .bind(kind.name())
        .bind(page)
        .bind(actor.id())
        .bind(actor.id())
        .insert_id(&mut *db)
        .await?;
        let url = if matches!(kind, PageImageKind::Gallery) {
            let display = variant(&path, VARIANTS[1])?;
            if created.contains(&display) {
                self.disks.url(Disk::Image, &display)?
            } else {
                url
            }
        } else {
            url
        };
        Ok((inserted as u32, url))
    }

    async fn check_page_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
        update: bool,
    ) -> DomainResult<()> {
        self.repo
            .lock_entity(db, EntityKey::new(page, EntityType::Page))
            .await?;
        if update && self.editor_draft_access {
            self.repo.block_editor_page_on(db, actor, page).await?;
            return Ok(());
        }
        let target = self
            .repo
            .visible_media_page_scoped_on(db, actor, page, true)
            .await?;
        if update {
            PermissionApplicator::new(self.repo, actor)
                .require(db, &target, Permission::Update)
                .await?;
        }
        Ok(())
    }

    async fn visible_on(&self, db: &mut DbConn, actor: &UserContext, id: u32) -> DomainResult<ImageRecord> {
        let row = self.row_on(db, id, true).await?;
        if !matches!(row.kind.as_str(), "gallery" | "drawio") {
            return Err(DomainError::NotFound);
        }
        self.check_page_on(db, actor, row.uploaded_to.ok_or(DomainError::NotFound)?, false)
            .await?;
        Ok(row)
    }

    pub(crate) async fn copy_conversion_cover(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        book: u64,
        shelf: u64,
    ) -> DomainResult<Vec<String>> {
        let containers = self.repo.table("entity_container_data");
        let images = self.repo.table("images");
        let source: Option<ImageRecord> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {images} r JOIN {containers} c ON c.image_id=r.id
             WHERE c.entity_id=? AND c.entity_type='book' AND r.type='cover_book' FOR UPDATE"
        )))
        .bind(book)
        .fetch_optional(&mut *db)
        .await?;
        let Some(source) = source else {
            return Ok(Vec::new());
        };
        match source.uploaded_to {
            Some(owner_book) if owner_book == book => {}
            Some(owner_book) => {
                let entities = self.repo.table("entities");
                let owner: Option<Entity> = crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT * FROM {entities} WHERE id=? AND type='book' AND deleted_at IS NULL"
                )))
                .bind(owner_book)
                .fetch_optional(&mut *db)
                .await?;
                let Some(owner) = owner else {
                    return Ok(Vec::new());
                };
                if !PermissionApplicator::new(self.repo, actor)
                    .check_on(&mut *db, &owner, Permission::View)
                    .await?
                {
                    return Ok(Vec::new());
                }
            }
            None => return Ok(Vec::new()),
        }
        if !matches!(
            self.path_owner_on(&mut *db, &source.path).await?,
            PathOwner::Unique(owner) if owner.id == source.id
        ) {
            return Ok(Vec::new());
        }
        let data = match self.read_image_data(&source).await {
            Err(DomainError::NotFound) => return Ok(Vec::new()),
            result => result?,
        };
        let extension = extension(&source.path);
        let kind = "cover_bookshelf";
        let processed = raster::process(data, &extension, self.stored_image_limit(kind)).await?;
        let folder = upload_folder("/uploads/images/cover_bookshelf", false);
        let path = format!("{folder}/{}.{extension}", nonce(24));
        let url = self.disks.url(Disk::Image, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }
        let mut created = Vec::new();
        let result = async {
            self.create_files(db, &path, processed, &mut created).await?;
            let id = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at)
                 VALUES (?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(source.name).bind(&path).bind(url).bind(kind).bind(shelf)
            .bind(actor.id()).bind(actor.id()).insert_id(&mut *db).await?;
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET image_id=? WHERE entity_type='bookshelf' AND entity_id=?"
            ))).bind(id).bind(shelf).execute(&mut *db).await?;
            Ok(())
        }.await;
        if let Err(err) = result {
            self.clean_created(&created).await;
            return Err(err);
        }
        Ok(created)
    }

    /// Looks up visible metadata and resolves the rendered image links.
    pub async fn details(&self, actor: &UserContext, id: u32) -> DomainResult<ImageRecord> {
        let mut row = self.visible(actor, id).await?;
        self.add_thumbnails(&mut row).await?;
        Ok(row)
    }

    async fn add_thumbnails(&self, row: &mut ImageRecord) -> DomainResult<()> {
        let mut urls = [row.url.clone(), row.url.clone()];
        for (dir, url) in VARIANTS.into_iter().zip(&mut urls) {
            let path = variant(&row.path, dir)?;
            if matches!(self.path_owner(&path).await?, PathOwner::None)
                && self.disks.open(Disk::Image, &path).await.is_ok()
            {
                *url = self.disks.url(Disk::Image, &path)?;
            }
        }
        let [gallery, display] = urls;
        row.thumbs = Some(Thumbnails { gallery, display });
        Ok(())
    }

    /// Checks an image own/all action against the actual uploading user.
    pub fn can_update(&self, actor: &UserContext, row: &ImageRecord) -> bool {
        owns(
            actor,
            row.created_by,
            Permission::ImageUpdateOwn,
            Permission::ImageUpdateAll,
        )
    }

    /// Checks the delete own/all action against the actual uploading user.
    pub fn can_delete(&self, actor: &UserContext, row: &ImageRecord) -> bool {
        owns(
            actor,
            row.created_by,
            Permission::ImageDeleteOwn,
            Permission::ImageDeleteAll,
        )
    }

    /// Renames an image without changing its storage URL.
    pub async fn rename(&self, actor: &UserContext, id: u32, name: &str) -> DomainResult<ImageRecord> {
        let name = display_name(name, 2)?;
        let actor = self.update_gallery(actor, id, Some(name), None, None).await?;
        self.details(&actor, id).await
    }

    /// Replaces an image without changing its format, and rebuilds the thumbnails.
    pub async fn replace(&self, actor: &UserContext, id: u32, name: &str, data: Vec<u8>) -> DomainResult<()> {
        self.update_gallery(actor, id, None, Some((name, data)), None)
            .await
            .map(|_| ())
    }

    /// Updates a page image's name and optional replacement in one mutation.
    pub async fn api_update_gallery(
        &self,
        actor: &UserContext,
        id: u32,
        name: Option<&str>,
        file: Option<(&str, Vec<u8>)>,
    ) -> DomainResult<ImageRecord> {
        let name = name.map(|value| display_name(value, 1)).transpose()?;
        let actor = self.update_gallery(actor, id, name, file, None).await?;
        self.details(&actor, id).await
    }

    /// Renames a gallery image only while the actor can still edit the manager page.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::media::ImageService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// service.update_for_page(actor, 7, 42, "Updated image").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_for_page(
        &self,
        actor: &UserContext,
        manager_page_id: u64,
        id: u32,
        name: &str,
    ) -> DomainResult<ImageRecord> {
        let service = Self::new(self.repo, self.disks).for_page_manager();
        let name = display_name(name, 2)?;
        let actor = service
            .update_gallery(actor, id, Some(name), None, Some(manager_page_id))
            .await?;
        service.details(&actor, id).await
    }

    async fn update_gallery(
        &self,
        actor: &UserContext,
        id: u32,
        name: Option<&str>,
        file: Option<(&str, Vec<u8>)>,
        manager_page_id: Option<u64>,
    ) -> DomainResult<UserContext> {
        let _mutation = self.disks.image_mutation.lock().await;
        let mut tx = self.repo.begin_domain().await?;
        let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        if let Some(page_id) = manager_page_id {
            self.check_page_on(&mut tx, &actor, page_id, true).await?;
        }
        let row = self.visible_on(&mut tx, &actor, id).await?;
        if !self.can_update(&actor, &row) {
            return Err(DomainError::Forbidden);
        }
        for page_id in manager_page_id.into_iter().chain(row.uploaded_to) {
            self.repo
                .require_mirror_editable(&mut tx, EntityKey::new(page_id, EntityType::Page))
                .await?;
        }
        let mut backups = Vec::new();
        let result = async {
            if let Some((filename, data)) = file {
                let ext = extension(filename);
                if ext != extension(&row.path) || (row.kind == "drawio" && ext != "png") {
                    return Err(DomainError::Invalid("replacement image must use the original extension"));
                }
                if !matches!(self.path_owner_on(&mut *tx, &row.path).await?, PathOwner::Unique(owner) if owner.id == id) {
                    return Err(DomainError::NotFound);
                }
                let processed = raster::process(data, &ext, self.image_limit(&row.kind)).await?;
                let thumb = variant(&row.path, VARIANTS[0])?;
                let scaled = variant(&row.path, VARIANTS[1])?;
                // Keep the original URL stable. Journal every overwritten/deleted
                // artifact before changing it, including a previously absent variant.
                for (path, data) in [
                    (row.path.as_str(), Some(processed.original)),
                    (&thumb, Some(processed.thumbnail)),
                    (&scaled, processed.scaled),
                ] {
                    if path != row.path && !matches!(self.path_owner_on(&mut *tx, path).await?, PathOwner::None) {
                        continue;
                    }
                    backups.push((path.to_owned(), self.backup(path).await?));
                    if let Some(data) = data {
                        self.put(path, processed.kind, data).await?;
                    } else {
                        self.disks.delete(Disk::Image, path).await?;
                    }
                }
            }
            let table = self.repo.table("images");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET name=COALESCE(?,name),updated_at=CURRENT_TIMESTAMP,updated_by=? WHERE id=?"
            )))
            .bind(name).bind(actor.id()).bind(id).execute(&mut *tx).await?;
            Ok(())
        }.await;
        if let Err(error) = result {
            self.restore_backups(backups).await;
            return Err(error);
        }
        if let Err(error) = tx.commit().await {
            self.restore_backups(backups).await;
            return Err(error.into());
        }
        if !backups.is_empty()
            && let Err(error) = self.remove_renditions(&row.path, true).await
        {
            log::warn!("Failed to clean up old renditions for image {id}: {error}");
        }
        Ok(actor)
    }

    async fn backup(&self, path: &str) -> DomainResult<Option<ImageBackup>> {
        let mut object = match self.disks.open(Disk::Image, path).await {
            Ok(object) => object,
            Err(DomainError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        let len = object.metadata().len;
        if len > self.disks.stored_image_limit {
            return Err(DomainError::Invalid("image file exceeds the raster limit"));
        }
        let mime = Raster::sniff(&object.prefix(32).await?).map_or("application/octet-stream", Raster::mime);
        let mut reader = object.reader(None).await?;
        let mut file = tokio::fs::File::from_std(tempfile::tempfile().map_err(|_| DomainError::Storage)?);
        if tokio::io::copy(&mut reader, &mut file)
            .await
            .map_err(|_| DomainError::Storage)?
            != len
        {
            return Err(DomainError::Storage);
        }
        file.rewind().await.map_err(|_| DomainError::Storage)?;
        Ok(Some(ImageBackup { file, len, mime }))
    }

    async fn restore_backups(&self, backups: Vec<(String, Option<ImageBackup>)>) {
        for (path, backup) in backups.into_iter().rev() {
            let result = if let Some(backup) = backup {
                self.disks
                    .put(Disk::Image, &path, backup.file, backup.len, backup.mime)
                    .await
            } else {
                self.disks.delete(Disk::Image, &path).await
            };
            if let Err(error) = result {
                log::warn!("Failed to restore image representation after replacement failed: {error}");
            }
        }
    }

    /// Rebuilds the canonical thumbnail renditions for an existing image.
    pub async fn rebuild(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        let mut tx = self.repo.begin_domain().await?;
        let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
        let row = self.visible_on(&mut tx, &actor, id).await?;
        if !self.can_update(&actor, &row) {
            return Err(DomainError::Forbidden);
        }
        if let Some(page_id) = row.uploaded_to {
            self.repo
                .require_mirror_editable(&mut tx, EntityKey::new(page_id, EntityType::Page))
                .await?;
        }
        if !matches!(self.path_owner_on(&mut tx, &row.path).await?, PathOwner::Unique(owner) if owner.id == id)
        {
            return Err(DomainError::NotFound);
        }
        let bytes = self.read_image_data(&row).await?;
        let processed =
            raster::process(bytes, &extension(&row.path), self.stored_image_limit(&row.kind)).await?;
        self.write_variants(
            &mut tx,
            &row.path,
            processed.kind,
            processed.thumbnail,
            processed.scaled,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Returns the original PNG bytes for a visible draw.io image.
    pub async fn drawing(&self, actor: &UserContext, id: u32) -> DomainResult<Vec<u8>> {
        let row = self.visible(actor, id).await?;
        if row.kind != "drawio" {
            return Err(DomainError::NotFound);
        }
        let bytes = self.image_data(&row).await?;
        if Raster::sniff(&bytes) != Some(Raster::Png) {
            return Err(DomainError::NotFound);
        }
        Ok(bytes)
    }

    fn image_limit(&self, kind: &str) -> u64 {
        if kind == "drawio" {
            self.disks.drawing_limit
        } else {
            raster::MAX_BYTES
        }
    }

    fn stored_image_limit(&self, _kind: &str) -> u64 {
        self.disks.stored_image_limit
    }

    async fn image_data(&self, row: &ImageRecord) -> DomainResult<Vec<u8>> {
        if !matches!(self.path_owner(&row.path).await?, PathOwner::Unique(owner) if owner.id == row.id) {
            return Err(DomainError::NotFound);
        }
        self.read_image_data(row).await
    }

    async fn read_image_data(&self, row: &ImageRecord) -> DomainResult<Vec<u8>> {
        let mut object = self.disks.open(Disk::Image, &row.path).await?;
        let len = object.metadata().len;
        if len > self.stored_image_limit(&row.kind) {
            return Err(DomainError::Invalid("image file exceeds the raster limit"));
        }
        object.prefix(len).await
    }

    /// Finds visible pages referencing an image URL for the delete confirmation.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::media::ImageService<'_>, actor: &oxshelf_core::auth::UserContext, image: &oxshelf_core::media::ImageRecord) -> oxshelf_core::DomainResult<()> {
    /// let pages = service.usage(actor, image).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn usage(&self, actor: &UserContext, image: &ImageRecord) -> DomainResult<Vec<Entity>> {
        let e = self.repo.table("entities");
        let p = self.repo.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.* FROM {e} e JOIN {p} p ON e.id=p.page_id \
             LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND "
        ));
        self.repo
            .kind()
            .contains_text(&mut q, "p.html", &image.url, false);
        let access = PermissionApplicator::new(self.repo, actor);
        access.restrict_media_page_sql(&mut q);
        if self.strict_hierarchy {
            access.restrict_page_chapter_sql(&mut q);
        }
        q.push(" ORDER BY e.id LIMIT 100");
        Ok(q.build_query_as().fetch_all(&self.repo.pool).await?)
    }

    /// Removes an image and its generated artifacts.
    pub async fn delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        self.delete_gallery(actor, id, None).await
    }

    /// Deletes a gallery image only while the actor can still edit the manager page.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::media::ImageService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// service.delete_for_page(actor, 7, 42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn delete_for_page(
        &self,
        actor: &UserContext,
        manager_page_id: u64,
        id: u32,
    ) -> DomainResult<()> {
        Self::new(self.repo, self.disks)
            .for_page_manager()
            .delete_gallery(actor, id, Some(manager_page_id))
            .await
    }

    async fn delete_gallery(
        &self,
        actor: &UserContext,
        id: u32,
        manager_page_id: Option<u64>,
    ) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        let mut tx = self.repo.begin_domain().await?;
        let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        if let Some(page_id) = manager_page_id {
            self.check_page_on(&mut tx, &actor, page_id, true).await?;
        }
        let row = self.visible_on(&mut tx, &actor, id).await?;
        if !self.can_delete(&actor, &row) {
            return Err(DomainError::Forbidden);
        }
        for page_id in manager_page_id.into_iter().chain(row.uploaded_to) {
            self.repo
                .require_mirror_editable(&mut tx, EntityKey::new(page_id, EntityType::Page))
                .await?;
        }
        let owned = matches!(self.path_owner_on(&mut *tx, &row.path).await?, PathOwner::Unique(owner) if owner.id == id);
        let table = self.repo.table("images");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if owned && let Err(error) = self.cleanup_deleted(&row.path).await {
            log::warn!("Failed to clean up files for deleted image {id}: {error}");
        }
        Ok(())
    }

    async fn cleanup_deleted(&self, path: &str) -> DomainResult<()> {
        if matches!(self.path_owner(path).await?, PathOwner::None) {
            let renditions = self.remove_renditions(path, false).await;
            self.disks.delete(Disk::Image, path).await?;
            renditions?;
        }
        Ok(())
    }

    async fn create_files(
        &self,
        db: &mut DbConn,
        path: &str,
        data: raster::Processed,
        created: &mut Vec<String>,
    ) -> DomainResult<()> {
        let thumbnail = variant(path, VARIANTS[0])?;
        let scaled = variant(path, VARIANTS[1])?;
        for (path, bytes) in [
            (path, Some(data.original)),
            (&thumbnail, Some(data.thumbnail)),
            (&scaled, data.scaled),
        ] {
            let Some(bytes) = bytes else { continue };
            let len = bytes.len() as u64;
            if !matches!(self.path_owner_on(&mut *db, path).await?, PathOwner::None)
                || !self
                    .disks
                    .write(Disk::Image, path, Cursor::new(bytes), len, data.kind.mime(), true)
                    .await?
            {
                return Err(DomainError::Storage);
            }
            created.push(path.to_owned());
        }
        Ok(())
    }

    pub(crate) async fn clean_created(&self, created: &[String]) {
        for path in created {
            if let Err(error) = self.disks.delete(Disk::Image, path).await {
                log::warn!("Failed to clean up newly created image object: {error}");
            }
        }
    }

    /// Reconciles newly created files after an uncertain commit by checking DB ownership
    /// on a fresh connection under the domain lock before deleting anything.
    pub(crate) async fn clean_created_after_uncertain_commit(&self, created: &[String]) {
        if created.is_empty() {
            return;
        }
        let _mutation = self.disks.image_mutation.lock().await;
        let _ = self.clean_created_reconciled_locked(Disk::Image, created).await;
    }

    /// Returns `true` if any created file was retained (either because DB ownership confirmed
    /// the commit succeeded or because reconciliation could not verify unowned status).
    async fn clean_created_reconciled_locked(&self, disk: Disk, created: &[String]) -> bool {
        if created.is_empty() {
            return false;
        }
        let Ok(mut tx) = self.repo.pool.begin_write().await else {
            log::warn!("Retaining newly created image objects after uncertain commit: database unavailable");
            return true;
        };
        if let Err(error) = self.repo.lock_domain(&mut tx).await {
            log::warn!("Retaining newly created image objects after uncertain commit: {error}");
            return true;
        }
        let mut retained = false;
        for path in created {
            match self.path_owner_on(&mut *tx, path).await {
                Ok(PathOwner::None) => {}
                Ok(_) => {
                    retained = true;
                    continue;
                }
                Err(error) => {
                    log::warn!("Retaining newly created image object after reconciliation error: {error}");
                    retained = true;
                    continue;
                }
            }
            if let Some(orig) = original_path(path) {
                match self.path_owner_on(&mut *tx, &orig).await {
                    Ok(PathOwner::None) => {}
                    Ok(_) => {
                        retained = true;
                        continue;
                    }
                    Err(error) => {
                        log::warn!(
                            "Retaining newly created image rendition after reconciliation error: {error}"
                        );
                        retained = true;
                        continue;
                    }
                }
            }
            if let Err(error) = self.disks.delete(disk, path).await {
                log::warn!("Failed to clean up unowned image object after uncertain commit: {error}");
                retained = true;
            }
        }
        retained
    }

    async fn put(&self, path: &str, kind: Raster, data: Vec<u8>) -> DomainResult<()> {
        let len = data.len() as u64;
        self.disks
            .put(Disk::Image, path, Cursor::new(data), len, kind.mime())
            .await
    }

    async fn write_variants(
        &self,
        db: &mut DbConn,
        path: &str,
        kind: Raster,
        thumbnail: Vec<u8>,
        scaled: Option<Vec<u8>>,
    ) -> DomainResult<()> {
        let thumb = variant(path, VARIANTS[0])?;
        if matches!(self.path_owner_on(&mut *db, &thumb).await?, PathOwner::None) {
            self.put(&thumb, kind, thumbnail).await?;
        }
        let scaled_key = variant(path, VARIANTS[1])?;
        if matches!(self.path_owner_on(db, &scaled_key).await?, PathOwner::None) {
            if let Some(scaled) = scaled {
                self.put(&scaled_key, kind, scaled).await?;
            } else {
                self.disks.delete(Disk::Image, &scaled_key).await?;
            }
        }
        Ok(())
    }

    async fn remove_renditions(&self, path: &str, keep_canonical: bool) -> DomainResult<()> {
        for rendition in self.disks.image_rendition_paths(path).await? {
            let folder = rendition
                .rsplit_once('/')
                .and_then(|(path, _)| path.rsplit('/').next());
            if keep_canonical && folder.is_some_and(|folder| VARIANTS.contains(&folder)) {
                continue;
            }
            // Preserve any rendition-looking path that has direct or ambiguous row ownership.
            if matches!(self.path_owner(&rendition).await?, PathOwner::None) {
                self.disks.delete(Disk::Image, &rendition).await?;
            }
        }
        Ok(())
    }
}

fn original_path(key: &str) -> Option<String> {
    let (folder, name) = key.rsplit_once('/')?;
    let (original, dir) = folder.rsplit_once('/')?;
    rendition_dir(dir).then(|| format!("/{original}/{name}"))
}

fn rendition_dir(dir: &str) -> bool {
    let Some((kind, dimensions)) = dir.split_once('-') else {
        return false;
    };
    let Some((width, height)) = dimensions.split_once('-') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match kind {
        "thumbs" => digits(width) && digits(height),
        "scaled" => {
            (digits(width) && (height.is_empty() || digits(height))) || (width.is_empty() && digits(height))
        }
        _ => false,
    }
}

fn variant(path: &str, kind: &str) -> DomainResult<String> {
    let (parent, name) = path.rsplit_once('/').ok_or(DomainError::NotFound)?;
    Ok(format!("{parent}/{kind}/{name}"))
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase())
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for c in deunicode::deunicode(name).chars() {
        if c.is_ascii_alphanumeric() {
            if dash && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(c.to_ascii_lowercase());
            dash = false;
        } else {
            dash = true;
        }
        if slug.len() >= 55 {
            break;
        }
    }
    if slug.is_empty() {
        nonce(10).to_ascii_lowercase()
    } else {
        slug
    }
}

fn display_name(name: &str, min: usize) -> DomainResult<&str> {
    let name = name.trim();
    if name.chars().any(char::is_control) || !(min..=191).contains(&name.chars().count()) {
        Err(DomainError::Invalid("invalid image name"))
    } else {
        Ok(name)
    }
}

pub(crate) fn owns(actor: &UserContext, owner: Option<u32>, own: Permission, all: Permission) -> bool {
    actor.has(all) || (owner == Some(actor.id()) && actor.has(own))
}

/// Validated cover data, prepared before starting a content mutation.
pub struct PreparedCover {
    name: String,
    extension: String,
    processed: raster::Processed,
}

impl ImageService<'_> {
    /// Validates and prepares an uploaded book or shelf cover.
    pub async fn prepare_cover(&self, name: &str, data: Vec<u8>) -> DomainResult<PreparedCover> {
        let name = display_name(name, 1)?.to_owned();
        let extension = extension(&name);
        let processed = raster::process_cover(data, &extension).await?;
        Ok(PreparedCover {
            name,
            extension,
            processed,
        })
    }

    /// Returns cover metadata only for the expected container and cover type.
    pub async fn api_cover(&self, key: EntityKey, id: u32) -> DomainResult<Option<ImageRecord>> {
        let cover = match self.row(id).await {
            Ok(cover) => cover,
            Err(DomainError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(
            (cover.kind == format!("cover_{}", key.kind.as_str()) && cover.uploaded_to == Some(key.id))
                .then_some(cover),
        )
    }

    pub(crate) async fn export_image_record(&self, url: &url::Url) -> DomainResult<ImageRecord> {
        let path = self.disks.image_url_path(url)?;
        let owner = match self.path_owner(&path).await? {
            PathOwner::None => {
                let original = original_path(&path).ok_or(DomainError::NotFound)?;
                self.path_owner(&original).await?
            }
            owner => owner,
        };
        match owner {
            PathOwner::Unique(row) if matches!(row.kind.as_str(), "gallery" | "drawio") => Ok(*row),
            _ => Err(DomainError::NotFound),
        }
    }

    /// Serves a configured image URL without making a request to the supplied host.
    ///
    /// For example, an app under `/wiki` accepts its own `/wiki/uploads/images/gallery/example.png` URL.
    pub async fn api_image_for_url(&self, actor: &UserContext, url: &url::Url) -> DomainResult<ServedImage> {
        let path = self.disks.image_url_path(url)?;
        self.serve(Some(actor), &path).await
    }

    /// Opens a visible gallery image from local or configured object storage.
    pub async fn api_gallery_data(&self, actor: &UserContext, id: u32) -> DomainResult<ServedImage> {
        let row = self.visible(actor, id).await?;
        if !matches!(self.path_owner(&row.path).await?, PathOwner::Unique(owner) if owner.id == id) {
            return Err(DomainError::NotFound);
        }
        let mut object = self.disks.open(Disk::Image, &row.path).await?;
        let mime = Raster::sniff(&object.prefix(32).await?)
            .ok_or(DomainError::Invalid("not a supported image"))?
            .mime();
        Ok(ServedImage { object, mime })
    }

    pub(crate) async fn change_cover_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        key: EntityKey,
        input: Option<PreparedCover>,
        created: &mut Vec<String>,
    ) -> DomainResult<Option<u32>> {
        let containers = self.repo.table("entity_container_data");
        let images = self.repo.table("images");
        let old = crate::db::query_scalar::<Option<u32>>(AssertSqlSafe(format!(
            "SELECT image_id FROM {containers} WHERE entity_id=? AND entity_type=? FOR UPDATE"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_one(&mut *db)
        .await?;
        let new = if let Some(cover) = input {
            let kind = format!("cover_{}", key.kind.as_str());
            let folder = upload_folder(&format!("/uploads/images/{kind}"), false);
            let path = format!("{folder}/{}.{}", nonce(24), cover.extension);
            let url = self.disks.url(Disk::Image, &path)?;
            if url.chars().count() > 191 {
                return Err(DomainError::Invalid(
                    "image URL is too long for the BookStack schema",
                ));
            }
            self.create_files(db, &path, cover.processed, created).await?;
            Some(crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at)
                 VALUES (?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            ))).bind(cover.name).bind(path).bind(url).bind(kind).bind(key.id).bind(actor.id()).bind(actor.id())
                .insert_id(&mut *db).await?)
        } else {
            None
        };
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {containers} SET image_id=? WHERE entity_id=? AND entity_type=?"
        )))
        .bind(new)
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *db)
        .await?;
        Ok(old)
    }

    /// Finds or removes unreferenced gallery and draw.io images and unused user avatars.
    ///
    /// The dry run never opens image storage for writing. When deleting, the usage
    /// check and row removal share the domain lock. A path with another owner is
    /// preserved, and a failed storage deletion leaves the row available for retry.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::media::ImageService<'_>) -> oxshelf_core::DomainResult<()> {
    /// let unused = service.cleanup_unused_images(true, true).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn cleanup_unused_images(&self, revisions: bool, dry_run: bool) -> DomainResult<Vec<String>> {
        let images = self.repo.table("images");
        let pages = self.repo.table("entity_page_data");
        let containers = self.repo.table("entity_container_data");
        let history = self.repo.table("page_revisions");
        let users = self.repo.table("users");
        // Match whole numeric attributes (quoted, HTML-escaped, or unquoted with an
        // explicit boundary). CAST keeps case-insensitive collations byte-exact on paths.
        let mysql = self.repo.kind().mysql_family();
        let drawing_mysql = "CONCAT('[[:space:]]drawio-diagram[[:space:]]*=[[:space:]]*(', q.double_quote,
            '0*', i.id, q.double_quote, '|', q.single_quote, '0*', i.id, q.single_quote,
            '|0*', i.id, '([[:space:]>/]|&gt;|&#0*62;|&#[xX]0*3[eE];|$))')";
        let drawing_portable = "'[[:space:]]drawio-diagram[[:space:]]*=[[:space:]]*(' || q.double_quote ||
            '0*' || i.id || q.double_quote || '|' || q.single_quote || '0*' || i.id || q.single_quote ||
            '|0*' || i.id || '([[:space:]>/]|&gt;|&#0*62;|&#[xX]0*3[eE];|$))'";
        let uses_image = |column: &str| -> String {
            match self.repo.kind() {
                crate::db::DbKind::MySql | crate::db::DbKind::MariaDb => format!(
                    "LOCATE(CAST(SUBSTRING_INDEX(i.path, '/', -1) AS BINARY), CAST({column} AS BINARY))>0"
                ),
                crate::db::DbKind::Postgres => format!("POSITION(split_part(i.path,'/',-1) IN {column})>0"),
                crate::db::DbKind::Sqlite => {
                    format!("INSTR({column},substr(i.path,length(rtrim(i.path,replace(i.path,'/','')))+1))>0")
                }
            }
        };
        let uses_drawing = |column: &str| -> String {
            if mysql {
                format!("{column} REGEXP {drawing_mysql}")
            } else if self.repo.kind() == crate::db::DbKind::Postgres {
                format!("{column} ~ ({drawing_portable})")
            } else {
                format!("{column} REGEXP ({drawing_portable})")
            }
        };
        let used = |alias: &str| {
            let html = format!("{alias}.html");
            let markdown = format!("{alias}.markdown");
            format!(
                "{} OR {} OR (i.type='drawio' AND ({} OR {}))",
                uses_image(&html),
                uses_image(&markdown),
                uses_drawing(&html),
                uses_drawing(&markdown)
            )
        };
        let container_used = format!(
            "{} OR (i.type='drawio' AND {})",
            uses_image("c.description_html"),
            uses_drawing("c.description_html")
        );
        let current = used("p");
        let revision = used("h");
        let query = format!(
            r#"SELECT i.id,i.path FROM {images} i CROSS JOIN (
                SELECT '("|&quot;|&#0*34;|&#[xX]0*22;)' AS double_quote,
                       '(''|&apos;|&#0*39;|&#[xX]0*27;)' AS single_quote
             ) q WHERE i.id>? AND (
                i.type IN ('gallery','drawio') OR (i.type='user' AND
                    NOT EXISTS (SELECT 1 FROM {users} u WHERE u.image_id=i.id)))
             AND NOT EXISTS (SELECT 1 FROM {pages} p WHERE {current})
             AND NOT EXISTS (SELECT 1 FROM {containers} c WHERE {container_used})
             AND (NOT ? OR NOT EXISTS (SELECT 1 FROM {history} h WHERE {revision}))
             ORDER BY i.id LIMIT 100"#
        );
        let _mutation = if dry_run {
            None
        } else {
            Some(self.disks.image_mutation.lock().await)
        };
        let mut last = 0u32;
        let mut paths = Vec::new();
        loop {
            let mut tx = self.repo.pool.begin_write().await?;
            if !dry_run {
                self.repo.lock_domain(&mut tx).await?;
            }
            let candidates: Vec<(u32, String)> = crate::db::query_as(AssertSqlSafe(query.as_str()))
                .bind(last)
                .bind(revisions)
                .fetch_all(&mut *tx)
                .await?;
            let final_batch = candidates.len() < 100;
            for (id, path) in candidates {
                last = id;
                if !dry_run {
                    if let Err(error) = self.delete_owned_image_files_on(&mut tx, id, &path).await {
                        // Keep the failed row and all later rows. Already removed files
                        // must not be reported as still present on the next run.
                        tx.commit().await?;
                        return Err(error);
                    }
                    crate::db::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=?")))
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
                paths.push(path);
            }
            tx.commit().await?;
            if final_batch {
                self.cleanup_pending_system_images_locked(dry_run, &mut paths)
                    .await?;
                return Ok(paths);
            }
        }
    }

    async fn cleanup_pending_system_images_locked(
        &self,
        dry_run: bool,
        paths: &mut Vec<String>,
    ) -> DomainResult<()> {
        let images = self.repo.table("images");
        let settings = self.repo.table("settings");
        let mut tx = self.repo.pool.begin_write().await?;
        if !dry_run {
            self.repo.lock_domain(&mut tx).await?;
        }
        let raw_queue: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {settings} WHERE setting_key=?{}",
            if dry_run { "" } else { " FOR UPDATE" }
        )))
        .bind(PENDING_SYSTEM_IMAGE_CLEANUPS_KEY)
        .fetch_optional(&mut *tx)
        .await?;
        let pending = parse_pending_system_cleanups(raw_queue.as_deref());
        if pending.is_empty() {
            tx.commit().await?;
            return Ok(());
        }
        let live_settings = self.non_user_setting_values_on(&mut tx).await?;
        let mut remaining: Vec<PendingSystemCleanup> = Vec::new();
        let mut storage_error: Option<DomainError> = None;
        for (idx, entry) in pending.iter().enumerate() {
            match self.find_system_image_on(&mut tx, &entry.value, !dry_run).await? {
                SystemImageLookup::Unique(id, path, url) => {
                    if live_settings
                        .iter()
                        .any(|raw| setting_references_system_image(raw, &path, &url))
                    {
                        remaining.push(entry.clone());
                        continue;
                    }
                    if !dry_run {
                        if matches!(self.path_owner_on(&mut *tx, &path).await?, PathOwner::Unique(owner) if owner.id == id)
                            && let Err(error) = self.disks.delete(Disk::SystemImage, &path).await
                        {
                            remaining.extend(pending[idx..].iter().cloned());
                            storage_error = Some(error);
                            break;
                        }
                        crate::db::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=?")))
                            .bind(id)
                            .execute(&mut *tx)
                            .await?;
                    }
                    paths.push(path);
                }
                SystemImageLookup::Ambiguous => {
                    log::warn!("Deferring queued system image cleanup: ambiguous metadata");
                    remaining.push(entry.clone());
                }
                SystemImageLookup::None => {
                    if entry.orphan
                        && let Some(norm) = normalize_system_image_path(&entry.value)
                        && matches!(self.path_owner_on(&mut *tx, &norm).await?, PathOwner::None)
                    {
                        if live_settings
                            .iter()
                            .any(|raw| setting_references_system_image(raw, &norm, &norm))
                        {
                            remaining.push(entry.clone());
                            continue;
                        }
                        match self.disks.open(Disk::SystemImage, &norm).await {
                            Ok(_) => {
                                if !dry_run
                                    && let Err(error) = self.disks.delete(Disk::SystemImage, &norm).await
                                {
                                    remaining.extend(pending[idx..].iter().cloned());
                                    storage_error = Some(error);
                                    break;
                                }
                                paths.push(norm);
                            }
                            Err(DomainError::NotFound) => {}
                            Err(error) => {
                                if !dry_run {
                                    remaining.extend(pending[idx..].iter().cloned());
                                    storage_error = Some(error);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        if !dry_run {
            self.write_pending_system_cleanups_on(&mut tx, &remaining).await?;
        }
        tx.commit().await?;
        if let Some(error) = storage_error {
            return Err(error);
        }
        Ok(())
    }

    async fn delete_owned_image_files_on(&self, db: &mut DbConn, id: u32, path: &str) -> DomainResult<()> {
        if matches!(self.path_owner_on(&mut *db, path).await?, PathOwner::Unique(owner) if owner.id == id) {
            for rendition in self.disks.image_rendition_paths(path).await? {
                if matches!(self.path_owner_on(&mut *db, &rendition).await?, PathOwner::None) {
                    self.disks.delete(Disk::Image, &rendition).await?;
                }
            }
            self.disks.delete(Disk::Image, path).await?;
        }
        Ok(())
    }

    /// Fetches, validates and atomically replaces a user's avatar for a trusted operator.
    ///
    /// Returns true if the new avatar is live but old files need a cleanup retry.
    /// The old image row is retained for the next forced image cleanup.
    ///
    /// ```no_run
    /// # async fn example(service: &oxshelf_core::media::ImageService<'_>, config: &oxshelf_core::config::OxShelfConfig) -> oxshelf_core::DomainResult<()> {
    /// if let Some(template) = config.avatar_url() {
    ///     service.refresh_user_avatar(config, template, 42, "user@example.test").await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn refresh_user_avatar(
        &self,
        config: &crate::config::OxShelfConfig,
        template: &str,
        user_id: u32,
        email: &str,
    ) -> DomainResult<bool> {
        use md5::{Digest, Md5};
        let email = email.trim().to_ascii_lowercase();
        let hash = hex::encode(Md5::digest(email.as_bytes()));
        let encoded: String = url::form_urlencoded::byte_serialize(email.as_bytes()).collect();
        let endpoint = template
            .replace("${hash}", &hash)
            .replace("${size}", "500")
            .replace("${email}", &encoded);
        let data = crate::ssr::SsrUrlValidator::from_config(config)
            .get_bytes(&endpoint, raster::MAX_BYTES, std::time::Duration::from_secs(5), 2)
            .await
            .map_err(|_| DomainError::Invalid("avatar fetch failed"))?;
        let (_, cleanup_pending) = self.install_user_avatar(user_id, data, true).await?;
        Ok(cleanup_pending)
    }

    /// Returns `true` if `user_id` already has a stored `user` avatar image.
    pub async fn user_has_avatar(&self, user_id: u32) -> DomainResult<bool> {
        let users = self.repo.table("users");
        let images = self.repo.table("images");
        let exists: bool = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(\
                SELECT 1 FROM {users} u \
                JOIN {images} i ON i.id = u.image_id AND i.type = 'user' \
                WHERE u.id = ? AND u.image_id > 0\
            )"
        )))
        .bind(user_id)
        .fetch_one(&self.repo.pool)
        .await?;
        Ok(exists)
    }

    /// Sniffs, decodes, stores, and attaches an externally fetched avatar image to `user_id`
    /// when the user does not already have an avatar.
    ///
    /// Enforces `WebSafeMimeSniffer` allowlisting plus `laravel-rust-image` decoding under M2
    /// dimension, pixel, and size caps, rejecting SVG/HTML/polyglot payloads.
    pub async fn assign_user_avatar(&self, user_id: u32, data: Vec<u8>) -> DomainResult<Option<ImageRecord>> {
        let (image, _) = self.install_user_avatar(user_id, data, false).await?;
        Ok(image)
    }

    /// Validates and decodes an avatar upload in memory before modifying any user record.
    pub async fn prepare_user_avatar(&self, data: Vec<u8>) -> DomainResult<PreparedAvatar> {
        let sniffed = crate::attachments::sniff_prefix(&data);
        let ext = match sniffed.mime {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => return Err(DomainError::Invalid("unsupported avatar image format")),
        };
        let processed = raster::process_cover(data, ext).await?;
        Ok(PreparedAvatar { ext, processed })
    }

    pub(crate) async fn change_user_avatar_on(
        &self,
        db: &mut DbConn,
        user_id: u32,
        avatar: Option<PreparedAvatar>,
        created: &mut Vec<String>,
    ) -> DomainResult<Option<u32>> {
        let users = self.repo.table("users");
        let images = self.repo.table("images");
        let current_image_id: Option<i32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT image_id FROM {users} WHERE id=? FOR UPDATE"
        )))
        .bind(user_id)
        .fetch_optional(&mut *db)
        .await?;
        let Some(current_image_id) = current_image_id else {
            return Err(DomainError::NotFound);
        };
        let old = (current_image_id > 0).then_some(current_image_id.unsigned_abs());
        let Some(prepared) = avatar else {
            crate::db::query(AssertSqlSafe(format!("UPDATE {users} SET image_id=0 WHERE id=?")))
                .bind(user_id)
                .execute(&mut *db)
                .await?;
            return Ok(old);
        };
        let ext = prepared.ext;
        let processed = prepared.processed;
        let folder = upload_folder("/uploads/images/user", false);
        let file_stem = format!("{}-avatar", nonce(16));
        let path = format!("{folder}/{file_stem}.{ext}");
        let name = format!("{file_stem}.{ext}");
        let url = self.disks.url(Disk::Image, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }
        self.create_files(db, &path, processed, created).await?;
        let inserted = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
             VALUES (?,?,?,'user',?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(&name)
        .bind(&path)
        .bind(&url)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .insert_id(&mut *db)
        .await?;
        let image_id = u32::try_from(inserted).map_err(|_| DomainError::Invalid("image ID out of range"))?;
        crate::db::query(AssertSqlSafe(format!("UPDATE {users} SET image_id=? WHERE id=?")))
            .bind(image_id)
            .bind(user_id)
            .execute(&mut *db)
            .await?;
        Ok(old)
    }

    pub(crate) async fn cleanup_replaced_avatar(&self, id: u32) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        self.cleanup_old_avatar(id).await
    }

    /// Validates and resizes a system image (`app-logo` or `app-icon`) in memory without writing to disk.
    pub async fn prepare_system_image(
        &self,
        name: &str,
        data: Vec<u8>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> DomainResult<PreparedSystemImage> {
        let name = display_name(name, 1)?.to_owned();
        let ext = extension(&name);
        let (encoded, kind) = raster::process_system(data, &ext, width, height, false).await?;
        Ok(PreparedSystemImage {
            name,
            ext,
            encoded,
            mime: kind.mime(),
        })
    }

    /// Validates, resizes, and encodes a square application icon variant (`app-icon*`) as PNG in memory.
    pub async fn prepare_system_icon(
        &self,
        name: &str,
        data: Vec<u8>,
        size: u32,
    ) -> DomainResult<PreparedSystemImage> {
        let name = display_name(name, 1)?.to_owned();
        let ext = extension(&name);
        let (encoded, kind) = raster::process_system(data, &ext, Some(size), Some(size), true).await?;
        Ok(PreparedSystemImage {
            name,
            ext: "png".to_owned(),
            encoded,
            mime: kind.mime(),
        })
    }

    /// Stores a previously prepared system image (`app-logo` or `app-icon`) on the system disk.
    pub async fn save_prepared_system_image(
        &self,
        actor: &UserContext,
        prepared: PreparedSystemImage,
    ) -> DomainResult<ImageRecord> {
        actor.require(Permission::SettingsManage)?;
        let folder = upload_folder("/uploads/images/system", false);
        let path = format!("{folder}/{}.{}", nonce(24), prepared.ext);
        let url = self.disks.url(Disk::SystemImage, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }
        let _mutation = self.disks.image_mutation.lock().await;
        let images = self.repo.table("images");
        let mut stored = false;
        let mut commit_attempted = false;
        let persisted: DomainResult<ImageRecord> = async {
            let mut tx = self.repo.begin_domain().await?;
            let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
            actor.require(Permission::SettingsManage)?;
            let encoded_len = prepared.encoded.len() as u64;
            self.disks.put(
                Disk::SystemImage,
                &path,
                std::io::Cursor::new(prepared.encoded),
                encoded_len,
                prepared.mime,
            ).await?;
            stored = true;
            let inserted = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
                 VALUES (?,?,?,'system',0,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(&prepared.name)
            .bind(&path)
            .bind(&url)
            .bind(actor.id())
            .bind(actor.id())
            .insert_id(&mut *tx)
            .await?;
            let id = u32::try_from(inserted)
                .map_err(|_| DomainError::Invalid("image ID out of range"))?;
            let row = self.row_on(&mut tx, id, false).await?;
            commit_attempted = true;
            tx.commit().await?;
            Ok(row)
        }
        .await;
        match persisted {
            Ok(row) => Ok(row),
            Err(err) => {
                if commit_attempted {
                    let retained = self
                        .clean_created_reconciled_locked(Disk::SystemImage, std::slice::from_ref(&path))
                        .await;
                    if retained
                        && let Err(queue_err) =
                            self.record_pending_system_image_cleanup_locked(&path, true).await
                    {
                        log::warn!(
                            "Failed to queue uncertain system image {path} for retry cleanup: {queue_err}"
                        );
                    }
                } else if stored && let Err(del_err) = self.disks.delete(Disk::SystemImage, &path).await {
                    log::warn!("Failed to clean up uncommitted system image {path}: {del_err}");
                    if let Err(queue_err) = self.record_pending_system_image_cleanup_locked(&path, true).await
                    {
                        log::warn!(
                            "Failed to queue uncommitted system image {path} for retry cleanup: {queue_err}"
                        );
                    }
                }
                Err(err)
            }
        }
    }

    /// Validates, resizes, and stores a system image (`app-logo` or `app-icon`) on the system disk.
    pub async fn save_system_image(
        &self,
        actor: &UserContext,
        name: &str,
        data: Vec<u8>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> DomainResult<ImageRecord> {
        actor.require(Permission::SettingsManage)?;
        let prepared = self.prepare_system_image(name, data, width, height).await?;
        self.save_prepared_system_image(actor, prepared).await
    }

    /// Records a system image URL or path for retry during subsequent `cleanup_unused_images` runs.
    pub async fn record_pending_system_image_cleanup(
        &self,
        actor: &UserContext,
        value: &str,
    ) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let mut tx = self.repo.begin_domain().await?;
        let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
        actor.require(Permission::SettingsManage)?;
        self.enqueue_pending_system_cleanup_on(&mut tx, value, false)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn enqueue_pending_system_cleanup_on(
        &self,
        db: &mut DbConn,
        value: &str,
        orphan: bool,
    ) -> DomainResult<()> {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed == "none" {
            return Ok(());
        }
        let settings = self.repo.table("settings");
        let raw_queue: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {settings} WHERE setting_key=? FOR UPDATE"
        )))
        .bind(PENDING_SYSTEM_IMAGE_CLEANUPS_KEY)
        .fetch_optional(&mut *db)
        .await?;
        let mut pending = parse_pending_system_cleanups(raw_queue.as_deref());
        let mut changed = false;
        if let Some(existing) = pending.iter_mut().find(|item| item.value == trimmed) {
            if orphan && !existing.orphan {
                existing.orphan = true;
                changed = true;
            }
        } else {
            pending.push(PendingSystemCleanup {
                value: trimmed.to_owned(),
                orphan,
            });
            changed = true;
        }
        if changed {
            self.write_pending_system_cleanups_on(db, &pending).await?;
        }
        Ok(())
    }

    async fn record_pending_system_image_cleanup_locked(
        &self,
        value: &str,
        orphan: bool,
    ) -> DomainResult<()> {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed == "none" {
            return Ok(());
        }
        let mut tx = self.repo.begin_domain().await?;
        self.enqueue_pending_system_cleanup_on(&mut tx, trimmed, orphan)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn non_user_setting_values_on(&self, db: &mut DbConn) -> DomainResult<Vec<String>> {
        let settings = self.repo.table("settings");
        let rows: Vec<(String, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT value,type FROM {settings} \
             WHERE setting_key NOT LIKE 'user:%' \
             AND setting_key <> ? \
             AND value <> ''"
        )))
        .bind(PENDING_SYSTEM_IMAGE_CLEANUPS_KEY)
        .fetch_all(&mut *db)
        .await?;
        let mut values = Vec::with_capacity(rows.len());
        for (raw, value_type) in rows {
            if (value_type == "array" || raw.trim_start().starts_with(['[', '{']))
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw)
            {
                collect_json_strings(&parsed, &mut values);
            }
            values.push(raw);
        }
        Ok(values)
    }

    async fn find_system_image_on(
        &self,
        db: &mut DbConn,
        value: &str,
        for_update: bool,
    ) -> DomainResult<SystemImageLookup> {
        let images = self.repo.table("images");
        let normalized = normalize_system_image_path(value);
        let bare = normalized
            .as_deref()
            .map(|p| p.trim_start_matches('/').to_owned());
        let lock = if for_update { " FOR UPDATE" } else { "" };
        let url_bytes = db.kind().exact_text("url");
        let path_bytes = db.kind().exact_text("path");
        let rows: Vec<(u32, String, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,path,url FROM {images} \
             WHERE type='system' AND ({url_bytes}=? OR {path_bytes}=? OR (? IS NOT NULL AND ({path_bytes}=? OR {path_bytes}=?))) \
             ORDER BY id{lock}"
        )))
        .bind(value)
        .bind(value)
        .bind(normalized.as_deref())
        .bind(normalized.as_deref())
        .bind(bare.as_deref())
        .fetch_all(&mut *db)
        .await?;
        let mut exact_url: Vec<_> = rows
            .iter()
            .filter(|(_, _, url)| url.as_bytes() == value.as_bytes())
            .cloned()
            .collect();
        match exact_url.len() {
            1 => {
                if let Some((id, path, url)) = exact_url.pop() {
                    return Ok(SystemImageLookup::Unique(id, path, url));
                }
            }
            n if n > 1 => return Ok(SystemImageLookup::Ambiguous),
            _ => {}
        }
        let mut exact_path: Vec<_> = rows
            .into_iter()
            .filter(|(_, path, _)| {
                let pb = path.as_bytes();
                pb == value.as_bytes()
                    || normalized.as_deref().is_some_and(|n| pb == n.as_bytes())
                    || bare.as_deref().is_some_and(|b| pb == b.as_bytes())
            })
            .collect();
        Ok(match exact_path.len() {
            0 => SystemImageLookup::None,
            1 => exact_path
                .pop()
                .map_or(SystemImageLookup::None, |(id, path, url)| {
                    SystemImageLookup::Unique(id, path, url)
                }),
            _ => SystemImageLookup::Ambiguous,
        })
    }

    async fn write_pending_system_cleanups_on(
        &self,
        db: &mut DbConn,
        pending: &[PendingSystemCleanup],
    ) -> DomainResult<()> {
        let settings = self.repo.table("settings");
        if pending.is_empty() {
            crate::db::query(AssertSqlSafe(format!(
                "DELETE FROM {settings} WHERE setting_key=?"
            )))
            .bind(PENDING_SYSTEM_IMAGE_CLEANUPS_KEY)
            .execute(&mut *db)
            .await?;
        } else {
            let encoded =
                serde_json::to_string(pending).map_err(|_| DomainError::Invalid("invalid cleanup queue"))?;
            let conflict = if db.kind().mysql_family() {
                "ON DUPLICATE KEY UPDATE value=VALUES(value),type='array',updated_at=CURRENT_TIMESTAMP"
            } else {
                "ON CONFLICT (setting_key) DO UPDATE SET value=excluded.value,type='array',updated_at=CURRENT_TIMESTAMP"
            };
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {settings} (setting_key,value,type,created_at,updated_at) \
                 VALUES (?,?,'array',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP) \
                 {conflict}"
            )))
            .bind(PENDING_SYSTEM_IMAGE_CLEANUPS_KEY)
            .bind(encoded)
            .execute(&mut *db)
            .await?;
        }
        Ok(())
    }

    /// Removes a previously stored system image matching the given setting URL or path
    /// when no application setting still references it.
    ///
    /// ```no_run
    /// # async fn example(images: &oxshelf_core::media::ImageService<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// images.delete_system_image_by_url(actor, "/uploads/images/system/logo.png").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn delete_system_image_by_url(&self, actor: &UserContext, value: &str) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let _mutation = self.disks.image_mutation.lock().await;
        let images = self.repo.table("images");
        let mut tx = self.repo.begin_domain().await?;
        let actor = self.repo.user_context_on(&mut tx, actor.id()).await?;
        actor.require(Permission::SettingsManage)?;
        if value.is_empty() || value == "none" {
            return Ok(());
        }
        match self.find_system_image_on(&mut tx, value, true).await? {
            SystemImageLookup::Unique(id, path, url) => {
                let live_settings = self.non_user_setting_values_on(&mut tx).await?;
                let referenced = live_settings
                    .iter()
                    .any(|raw| setting_references_system_image(raw, &path, &url));
                if !referenced {
                    if matches!(self.path_owner_on(&mut *tx, &path).await?, PathOwner::Unique(owner) if owner.id == id)
                    {
                        self.disks.delete(Disk::SystemImage, &path).await?;
                    }
                    crate::db::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=?")))
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                } else {
                    self.enqueue_pending_system_cleanup_on(&mut tx, &path, false)
                        .await?;
                }
            }
            SystemImageLookup::Ambiguous => {
                log::warn!("Deferring system image deletion: ambiguous metadata");
                self.enqueue_pending_system_cleanup_on(&mut tx, value, false)
                    .await?;
            }
            SystemImageLookup::None => {}
        }
        tx.commit().await?;
        Ok(())
    }

    async fn install_user_avatar(
        &self,
        user_id: u32,
        data: Vec<u8>,
        replace: bool,
    ) -> DomainResult<(Option<ImageRecord>, bool)> {
        let prepared = self.prepare_user_avatar(data).await?;
        self.install_prepared_avatar(user_id, prepared, replace).await
    }

    async fn install_prepared_avatar(
        &self,
        user_id: u32,
        prepared: PreparedAvatar,
        replace: bool,
    ) -> DomainResult<(Option<ImageRecord>, bool)> {
        let ext = prepared.ext;
        let processed = prepared.processed;
        let folder = upload_folder("/uploads/images/user", false);
        let file_stem = format!("{}-avatar", nonce(16));
        let path = format!("{folder}/{file_stem}.{ext}");
        let name = format!("{file_stem}.{ext}");
        let url = self.disks.url(Disk::Image, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }

        let _mutation = self.disks.image_mutation.lock().await;
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<Option<(ImageRecord, i32)>> = async {
            let mut tx = self.repo.begin_domain().await?;
            let users = self.repo.table("users");
            let images = self.repo.table("images");
            let current_image_id: Option<i32> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT image_id FROM {users} WHERE id=? FOR UPDATE"
            )))
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(current_image_id) = current_image_id else {
                return Err(DomainError::NotFound);
            };
            if current_image_id > 0 && !replace {
                let has_row: bool = crate::db::query_scalar(AssertSqlSafe(format!(
                    "SELECT EXISTS(SELECT 1 FROM {images} WHERE id=? AND type='user')"
                )))
                .bind(current_image_id)
                .fetch_one(&mut *tx)
                .await?;
                if has_row {
                    return Ok(None);
                }
            }

            self.create_files(&mut tx, &path, processed, &mut created).await?;
            let inserted = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
                 VALUES (?,?,?,'user',?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(&name)
            .bind(&path)
            .bind(&url)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .insert_id(&mut *tx)
            .await?;
            let image_id = u32::try_from(inserted)
                .map_err(|_| DomainError::Invalid("image ID out of range"))?;
            crate::db::query(AssertSqlSafe(format!("UPDATE {users} SET image_id=? WHERE id=?")))
                .bind(image_id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            let row = self.row_on(&mut tx, image_id, false).await?;
            commit_attempted = true;
            tx.commit().await?;
            Ok(Some((row, current_image_id)))
        }
        .await;

        match result {
            Ok(Some((image, old))) => {
                let pending =
                    replace && old > 0 && self.cleanup_old_avatar(old.unsigned_abs()).await.is_err();
                Ok((Some(image), pending))
            }
            Ok(None) => Ok((None, false)),
            Err(error) => {
                if commit_attempted {
                    self.clean_created_reconciled_locked(Disk::Image, &created).await;
                } else {
                    self.clean_created(&created).await;
                }
                Err(error)
            }
        }
    }

    async fn cleanup_old_avatar(&self, id: u32) -> DomainResult<()> {
        let images = self.repo.table("images");
        let users = self.repo.table("users");
        let mut tx = self.repo.begin_domain().await?;
        let path: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT path FROM {images} i WHERE i.id=? AND i.type='user'
             AND NOT EXISTS (SELECT 1 FROM {users} u WHERE u.image_id=i.id)"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(path) = path {
            self.delete_owned_image_files_on(&mut tx, id, &path).await?;
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn cleanup_replaced_cover(&self, key: EntityKey, id: u32) -> DomainResult<()> {
        let kind = match key.kind {
            EntityType::Book => "cover_book",
            EntityType::Shelf => "cover_bookshelf",
            _ => return Ok(()),
        };
        let containers = self.repo.table("entity_container_data");
        let images = self.repo.table("images");
        let _mutation = self.disks.image_mutation.lock().await;
        let mut tx = self.repo.begin_domain().await?;
        let path: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT i.path FROM {images} i WHERE i.id=? AND i.type=? \
             AND NOT EXISTS (SELECT 1 FROM {containers} c WHERE c.image_id=i.id)"
        )))
        .bind(id)
        .bind(kind)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(path) = path {
            self.delete_owned_image_files_on(&mut tx, id, &path).await?;
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

const PENDING_SYSTEM_IMAGE_CLEANUPS_KEY: &str = "oxshelf-pending-system-image-cleanups";

enum SystemImageLookup {
    None,
    Unique(u32, String, String),
    Ambiguous,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
struct PendingSystemCleanup {
    value: String,
    #[serde(default)]
    orphan: bool,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum PendingSystemCleanupWire {
    Structured(PendingSystemCleanup),
    Legacy(String),
}

fn parse_pending_system_cleanups(raw: Option<&str>) -> Vec<PendingSystemCleanup> {
    raw.and_then(|s| serde_json::from_str::<Vec<PendingSystemCleanupWire>>(s).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|item| match item {
            PendingSystemCleanupWire::Structured(entry) => entry,
            PendingSystemCleanupWire::Legacy(value) => PendingSystemCleanup { value, orphan: false },
        })
        .collect()
}

fn collect_json_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) if !s.is_empty() => out.push(s.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_strings(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values() {
                collect_json_strings(item, out);
            }
        }
        _ => {}
    }
}

/// Extracts the canonical `/uploads/images/system/...` path from a raw setting value
/// (bare path, mounted path, or absolute URL with optional query string or fragment).
pub fn normalize_system_image_path(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == "none" {
        return None;
    }
    let raw_path = if let Ok(parsed) = url::Url::parse(trimmed) {
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        parsed.path().to_owned()
    } else {
        trimmed.split(['?', '#']).next().unwrap_or(trimmed).to_owned()
    };
    let decoded = percent_encoding::percent_decode_str(&raw_path)
        .decode_utf8()
        .ok()?;
    let rel = if let Some(rest) = decoded.strip_prefix("/uploads/images/system/") {
        rest
    } else if let Some(rest) = decoded.strip_prefix("uploads/images/system/") {
        rest
    } else if let Some((_, rest)) = decoded.rsplit_once("/uploads/images/system/") {
        rest
    } else {
        return None;
    };
    if rel.is_empty()
        || rel.starts_with('/')
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    Some(format!("/uploads/images/system/{rel}"))
}

fn text_references_system_image(
    text: &str,
    canonical: Option<&str>,
    bare: &str,
    target_bare: Option<&str>,
) -> bool {
    if !bare.is_empty() && text.contains(bare) {
        return true;
    }
    if let Some(tb) = target_bare
        && text.contains(tb)
    {
        return true;
    }
    let pct_decoded = percent_encoding::percent_decode_str(text).decode_utf8_lossy();
    if !bare.is_empty() && pct_decoded.contains(bare) {
        return true;
    }
    if let Some(tb) = target_bare
        && pct_decoded.contains(tb)
    {
        return true;
    }
    if let Some(target) = canonical {
        if normalize_system_image_path(text).as_deref() == Some(target) {
            return true;
        }
        for token in text.split(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ';' | ',' | '=')
        }) {
            if !token.is_empty() && normalize_system_image_path(token).as_deref() == Some(target) {
                return true;
            }
        }
    }
    false
}

fn setting_references_system_image(raw_value: &str, path: &str, url: &str) -> bool {
    if raw_value == path || raw_value == url {
        return true;
    }
    let canonical = normalize_system_image_path(path);
    if let (Some(target), Some(cand)) = (&canonical, normalize_system_image_path(raw_value))
        && cand == *target
    {
        return true;
    }
    let bare = path.trim_start_matches('/');
    let target_bare = canonical.as_deref().map(|t| t.trim_start_matches('/'));
    if text_references_system_image(raw_value, canonical.as_deref(), bare, target_bare) {
        return true;
    }
    if raw_value.contains('<') || raw_value.contains('&') {
        // Parse compound HTML (e.g. app-custom-head) with the HTML5 parser so all
        // WHATWG named and numeric character references in attributes and text decode faithfully.
        let doc = dom_query::Document::from(raw_value);
        for node in doc.select("*").nodes() {
            for attr in node.attrs() {
                if text_references_system_image(&attr.value, canonical.as_deref(), bare, target_bare) {
                    return true;
                }
            }
            if matches!(
                node.node_name().as_deref(),
                Some("style" | "STYLE" | "script" | "SCRIPT")
            ) && text_references_system_image(&node.text(), canonical.as_deref(), bare, target_bare)
            {
                return true;
            }
        }
        if text_references_system_image(&doc.root().text(), canonical.as_deref(), bare, target_bare) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_system_image_path_matches_query_mount_and_storage_prefix_urls() {
        let canonical = "/uploads/images/system/2026-12/abc123.png";
        for input in [
            "/uploads/images/system/2026-12/abc123.png",
            "uploads/images/system/2026-12/abc123.png?v=1",
            "/wiki/uploads/images/system/2026-12/abc123.png?v=2#frag",
            "https://example.test/uploads/images/system/2026-12/abc123.png?v=1",
            "https://example.test/wiki/assets/uploads/images/system/2026-12/abc123.png?v=1",
        ] {
            assert_eq!(
                normalize_system_image_path(input).as_deref(),
                Some(canonical),
                "{input}"
            );
            assert!(
                setting_references_system_image(
                    input,
                    canonical,
                    "https://example.test/uploads/images/system/2026-12/abc123.png"
                ),
                "{input}"
            );
        }
        for compound in [
            r#"<link rel="icon" href="/uploads/images/system/2026-12/%61bc123.png">"#,
            r#"<link rel="icon" href="/uploads/images/system/2026-12/abc123&period;png">"#,
            r#"<link rel="icon" href="/uploads/images/system/2026-12/%61bc123&period;png?v=1">"#,
            r#"<link rel=icon href=/wiki/uploads/images/system/2026-12/%61bc123.png?v=2>"#,
            r#"<link rel="icon" href="/uploads/images/system/2026-12/&#x61;bc123.png">"#,
            r#"<style>body{background:url(https://example.test/uploads/images/system/2026-12/%61bc123.png)}</style>"#,
        ] {
            assert!(
                setting_references_system_image(
                    compound,
                    canonical,
                    "https://example.test/uploads/images/system/2026-12/abc123.png"
                ),
                "compound setting must match: {compound}"
            );
        }
        assert!(!setting_references_system_image(
            r#"<link rel="icon" href="/uploads/images/system/2026-12/other.png">"#,
            canonical,
            "https://example.test/uploads/images/system/2026-12/abc123.png"
        ));
        assert_eq!(
            normalize_system_image_path("/uploads/images/system/../secret.png"),
            None
        );
        assert_eq!(normalize_system_image_path("javascript:alert(1)"), None);
    }

    #[test]
    fn only_supported_rendition_folders_resolve_to_an_original() {
        for dir in ["thumbs-150-150", "scaled-500-", "scaled--200", "scaled-500-200"] {
            let path = format!("uploads/images/gallery/month/{dir}/picture.png");
            assert_eq!(
                original_path(&path).as_deref(),
                Some("/uploads/images/gallery/month/picture.png")
            );
        }
        for dir in [
            "thumbs-test",
            "thumbs--150",
            "thumbs-150-",
            "thumbs-150-150-150",
            "scaled--",
            "scaled-a-9",
            "scaled-9",
            "scaled-١-",
        ] {
            let path = format!("uploads/images/gallery/month/{dir}/picture.png");
            assert_eq!(original_path(&path), None, "{dir}");
        }
    }
}
