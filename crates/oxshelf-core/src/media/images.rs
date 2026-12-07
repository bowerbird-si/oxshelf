use std::io::Cursor;

use serde::Serialize;
use sqlx::{AssertSqlSafe, MySql, MySqlConnection, QueryBuilder};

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

const SELECT: &str = "r.id,r.name,r.path,r.url,r.type,r.uploaded_to,r.created_by,r.updated_by,DATE_FORMAT(r.created_at,'%Y-%m-%d %H:%i:%s') AS created_at,DATE_FORMAT(r.updated_at,'%Y-%m-%d %H:%i:%s') AS updated_at";
const VARIANTS: [&str; 2] = ["thumbs-150-150", "scaled-1680-"];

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
    created_at: Option<String>,
    updated_at: Option<String>,
    #[sqlx(skip)]
    thumbs: Option<Thumbnails>,
}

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
    /// BookStack's `page`, `book` or unfiltered gallery selection.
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
}

impl<'a> ImageService<'a> {
    /// Constructs the image service for the given repository and configured disks.
    pub fn new(repo: &'a Repository, disks: &'a MediaStorage) -> Self {
        Self { repo, disks }
    }

    async fn row(&self, id: u32) -> DomainResult<ImageRecord> {
        let table = self.repo.prefix.table("images");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} r WHERE id=?"
        )))
        .bind(id)
        .fetch_optional(&self.repo.pool)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn path_owner(&self, path: &str) -> DomainResult<PathOwner> {
        self.path_owner_on(&self.repo.pool, path).await
    }

    async fn path_owner_on<'db>(
        &self,
        db: impl sqlx::Executor<'db, Database = MySql>,
        path: &str,
    ) -> DomainResult<PathOwner> {
        let bare = path.strip_prefix('/').unwrap_or(path);
        let rooted = format!("/{bare}");
        let table = self.repo.prefix.table("images");
        // The BookStack schema uses a case/accent-insensitive collation.
        // Disk paths are byte-exact. Ambiguous metadata must not grant access.
        let mut rows: Vec<ImageRecord> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} r WHERE path IN (?,?) AND CAST(path AS BINARY) IN (?,?) LIMIT 2"
        )))
        .bind(&rooted)
        .bind(bare)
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
                        self.repo.visible_media_page(actor, id).await?;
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
        let mut object = self.disks.open(disk, image_key).await?;
        let mime = Raster::sniff(&object.prefix(32).await?)
            .ok_or(DomainError::NotFound)?
            .mime();
        Ok(ServedImage { object, mime })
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
        let page = self.repo.visible_media_page(actor, id).await?;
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
        let table = self.repo.prefix.table("images");
        // PermissionApplicator expects the joined relation to expose r.page_id.
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT {SELECT} FROM (SELECT i.*,i.uploaded_to AS page_id FROM {table} i) r WHERE r.type="
        ));
        q.push_bind(kind.name());
        PermissionApplicator::new(self.repo, actor).restrict_page_relation_sql(&mut q);
        if let Some(page) = page {
            if filter.filter_type == Some("page") {
                q.push(" AND r.page_id=").push_bind(page.key.id);
            } else if let (Some("book"), Some(book)) = (filter.filter_type, page.book_id) {
                let entities = self.repo.prefix.table("entities");
                q.push(format!(
                    " AND r.page_id IN (SELECT id FROM {entities} WHERE type='page' AND book_id="
                ))
                .push_bind(book)
                .push(")");
            }
        }
        if let Some(search) = filter.search.filter(|s| !s.is_empty()) {
            q.push(" AND INSTR(r.name, ").push_bind(search).push(")>0");
        }
        q.push(" ORDER BY r.created_at DESC,r.id DESC LIMIT ")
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

    /// Creates a gallery upload with an optional display name distinct from its filename.
    pub async fn create_gallery(
        &self,
        actor: &UserContext,
        page: u64,
        filename: &str,
        data: Vec<u8>,
        name: Option<&str>,
    ) -> DomainResult<ImageRecord> {
        self.create_named(actor, PageImageKind::Gallery, page, filename, data, name)
            .await
    }

    async fn create_named(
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
        let mut db = self.repo.pool.acquire().await?;
        let mut created = Vec::new();
        if let Err(error) = self.create_files(&mut db, &path, processed, &mut created).await {
            self.clean_created(&created).await;
            return Err(error);
        }
        let table = self.repo.prefix.table("images");
        let insert = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) VALUES (?,?,?,?,?,?,?,NOW(),NOW())"
        )))
        .bind(display).bind(&path).bind(url).bind(kind.name()).bind(page).bind(actor.id()).bind(actor.id())
        .execute(&mut *db).await;
        drop(db);
        let id = match insert {
            Ok(done) => done.last_insert_id() as u32,
            Err(error) => {
                self.clean_created(&created).await;
                return Err(error.into());
            }
        };
        self.details(actor, id).await
    }

    pub(crate) async fn copy_conversion_cover(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        book: u64,
        shelf: u64,
    ) -> DomainResult<Vec<String>> {
        let containers = self.repo.prefix.table("entity_container_data");
        let images = self.repo.prefix.table("images");
        let source: Option<ImageRecord> = sqlx::query_as(AssertSqlSafe(format!(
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
                let entities = self.repo.prefix.table("entities");
                let owner: Option<Entity> = sqlx::query_as(AssertSqlSafe(format!(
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
            let id = sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at)
                 VALUES (?,?,?,?,?,?,?,NOW(),NOW())"
            )))
            .bind(source.name).bind(&path).bind(url).bind(kind).bind(shelf)
            .bind(actor.id()).bind(actor.id()).execute(&mut *db).await?.last_insert_id();
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET image_id=? WHERE entity_type='bookshelf' AND entity_id=?"
            ))).bind(id).bind(shelf).execute(db).await?;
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
        let _mutation = self.disks.image_mutation.lock().await;
        let row = self.visible(actor, id).await?;
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        let name = display_name(name, 2)?;
        let table = self.repo.prefix.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,updated_by=?,updated_at=NOW() WHERE id=?"
        )))
        .bind(name)
        .bind(actor.id())
        .bind(id)
        .execute(&self.repo.pool)
        .await?;
        self.details(actor, id).await
    }

    /// Replaces an image without changing its format, and rebuilds the thumbnails.
    pub async fn replace(&self, actor: &UserContext, id: u32, name: &str, data: Vec<u8>) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        let row = self.visible(actor, id).await?;
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        let ext = extension(name);
        if ext != extension(&row.path) {
            return Err(DomainError::Invalid(
                "replacement image must use the original extension",
            ));
        }
        if !matches!(self.path_owner(&row.path).await?, PathOwner::Unique(owner) if owner.id == row.id) {
            return Err(DomainError::NotFound);
        }
        let processed = raster::process(data, &ext, self.image_limit(&row.kind)).await?;
        self.write_image(&row.path, processed).await?;
        let table = self.repo.prefix.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET updated_at=NOW(),updated_by=? WHERE id=?"
        )))
        .bind(actor.id())
        .bind(id)
        .execute(&self.repo.pool)
        .await?;
        Ok(())
    }

    /// Updates a gallery image's name and optional replacement in one mutation.
    pub async fn api_update_gallery(
        &self,
        actor: &UserContext,
        id: u32,
        name: Option<&str>,
        file: Option<(&str, Vec<u8>)>,
    ) -> DomainResult<ImageRecord> {
        let _mutation = self.disks.image_mutation.lock().await;
        let row = self.visible(actor, id).await?;
        if row.kind != "gallery" {
            return Err(DomainError::NotFound);
        }
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        let name = name.map(|value| display_name(value, 1)).transpose()?;
        if let Some((filename, data)) = file {
            let ext = extension(filename);
            if ext != extension(&row.path) {
                return Err(DomainError::Invalid(
                    "replacement image must use the original extension",
                ));
            }
            if !matches!(self.path_owner(&row.path).await?, PathOwner::Unique(owner) if owner.id == row.id) {
                return Err(DomainError::NotFound);
            }
            let processed = raster::process(data, &ext, self.image_limit(&row.kind)).await?;
            self.write_image(&row.path, processed).await?;
        }
        let table = self.repo.prefix.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=COALESCE(?,name),updated_at=NOW(),updated_by=? WHERE id=?"
        )))
        .bind(name)
        .bind(actor.id())
        .bind(id)
        .execute(&self.repo.pool)
        .await?;
        self.details(actor, id).await
    }

    /// Rebuilds the canonical thumbnail renditions for an existing image.
    pub async fn rebuild(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        let row = self.visible(actor, id).await?;
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        let bytes = self.image_data(&row).await?;
        let processed =
            raster::process(bytes, &extension(&row.path), self.stored_image_limit(&row.kind)).await?;
        self.write_variants(&row.path, processed.kind, processed.thumbnail, processed.scaled)
            .await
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
    pub async fn usage(&self, actor: &UserContext, image: &ImageRecord) -> DomainResult<Vec<Entity>> {
        let e = self.repo.prefix.table("entities");
        let p = self.repo.prefix.table("entity_page_data");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT e.* FROM {e} e JOIN {p} p ON e.id=p.page_id \
             LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=0 AND INSTR(p.html,"
        ));
        q.push_bind(&image.url).push(")>0");
        PermissionApplicator::new(self.repo, actor).restrict_media_page_sql(&mut q);
        q.push(" ORDER BY e.id LIMIT 100");
        Ok(q.build_query_as().fetch_all(&self.repo.pool).await?)
    }

    /// Removes an image and its generated artifacts.
    pub async fn delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        let row = self.visible(actor, id).await?;
        if !self.can_delete(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        self.remove_files(&row).await?;
        let table = self.repo.prefix.table("images");
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&self.repo.pool)
            .await?;
        Ok(())
    }

    async fn create_files(
        &self,
        db: &mut MySqlConnection,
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
            let _ = self.disks.delete(Disk::Image, path).await;
        }
    }

    async fn write_image(&self, path: &str, data: raster::Processed) -> DomainResult<()> {
        self.put(path, data.kind, data.original).await?;
        self.write_variants(path, data.kind, data.thumbnail, data.scaled)
            .await
    }

    async fn put(&self, path: &str, kind: Raster, data: Vec<u8>) -> DomainResult<()> {
        let len = data.len() as u64;
        self.disks
            .put(Disk::Image, path, Cursor::new(data), len, kind.mime())
            .await
    }

    async fn write_variants(
        &self,
        path: &str,
        kind: Raster,
        thumbnail: Vec<u8>,
        scaled: Option<Vec<u8>>,
    ) -> DomainResult<()> {
        let thumb = variant(path, VARIANTS[0])?;
        if matches!(self.path_owner(&thumb).await?, PathOwner::None) {
            self.put(&thumb, kind, thumbnail).await?;
        }
        let scaled_key = variant(path, VARIANTS[1])?;
        if matches!(self.path_owner(&scaled_key).await?, PathOwner::None) {
            if let Some(scaled) = scaled {
                self.put(&scaled_key, kind, scaled).await?;
            } else {
                self.disks.delete(Disk::Image, &scaled_key).await?;
            }
        }
        Ok(())
    }

    async fn remove_files(&self, row: &ImageRecord) -> DomainResult<()> {
        if !matches!(self.path_owner(&row.path).await?, PathOwner::Unique(owner) if owner.id == row.id) {
            return Ok(());
        }
        for rendition in self.disks.image_rendition_paths(&row.path).await? {
            // Preserve any rendition-looking path that has direct or ambiguous row ownership.
            if matches!(self.path_owner(&rendition).await?, PathOwner::None) {
                self.disks.delete(Disk::Image, &rendition).await?;
            }
        }
        self.disks.delete(Disk::Image, &row.path).await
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
        let processed = raster::process(data, &extension, self.image_limit("cover_book")).await?;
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

    /// Resolves a gallery URL from the database, without fetching a user-supplied URL.
    pub async fn api_gallery_by_url(&self, actor: &UserContext, url: &str) -> DomainResult<ImageRecord> {
        let table = self.repo.prefix.table("images");
        let matches: Vec<ImageRecord> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} r WHERE type='gallery' AND url=? AND CAST(url AS BINARY)=CAST(? AS BINARY) LIMIT 2"
        ))).bind(url).bind(url).fetch_all(&self.repo.pool).await?;
        let [row]: [ImageRecord; 1] = matches.try_into().map_err(|_| DomainError::NotFound)?;
        self.owning_page(actor, &row).await?;
        Ok(row)
    }

    /// Opens a visible gallery image from local or configured object storage.
    pub async fn api_gallery_data(&self, actor: &UserContext, id: u32) -> DomainResult<ServedImage> {
        let row = self.visible(actor, id).await?;
        if row.kind != "gallery"
            || !matches!(self.path_owner(&row.path).await?, PathOwner::Unique(owner) if owner.id == id)
        {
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
        db: &mut MySqlConnection,
        actor: &UserContext,
        key: EntityKey,
        input: Option<PreparedCover>,
        created: &mut Vec<String>,
    ) -> DomainResult<Option<u32>> {
        let containers = self.repo.prefix.table("entity_container_data");
        let images = self.repo.prefix.table("images");
        let old = sqlx::query_scalar::<_, Option<u32>>(AssertSqlSafe(format!(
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
            Some(sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at)
                 VALUES (?,?,?,?,?,?,?,NOW(),NOW())"
            ))).bind(cover.name).bind(path).bind(url).bind(kind).bind(key.id).bind(actor.id()).bind(actor.id())
                .execute(&mut *db).await?.last_insert_id())
        } else {
            None
        };
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {containers} SET image_id=? WHERE entity_id=? AND entity_type=?"
        )))
        .bind(new)
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(db)
        .await?;
        Ok(old)
    }

    pub(crate) async fn cleanup_replaced_cover(&self, key: EntityKey, id: u32) -> DomainResult<()> {
        let Some(row) = self.api_cover(key, id).await? else {
            return Ok(());
        };
        let containers = self.repo.prefix.table("entity_container_data");
        let images = self.repo.prefix.table("images");
        let referenced: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {containers} WHERE image_id=?)"
        )))
        .bind(id)
        .fetch_one(&self.repo.pool)
        .await?;
        if !referenced {
            self.remove_files(&row).await?;
            sqlx::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=?")))
                .bind(id)
                .execute(&self.repo.pool)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
