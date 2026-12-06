use std::io::Cursor;

use serde::Serialize;
use sqlx::{AssertSqlSafe, MySql, QueryBuilder};

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::StorageMode,
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
    settings::{SettingsRepo, truthy},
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

    async fn by_path(&self, path: &str) -> DomainResult<ImageRecord> {
        let table = self.repo.prefix.table("images");
        // The BookStack schema uses a case/accent-insensitive collation.
        // Disk paths are byte-exact. Ambiguous metadata must not grant access.
        let mut rows: Vec<ImageRecord> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {SELECT} FROM {table} r WHERE path IN (?,?) AND CAST(path AS BINARY) IN (?,?) LIMIT 2"
        )))
        .bind(path)
        .bind(&path[1..])
        .bind(path)
        .bind(&path[1..])
        .fetch_all(&self.repo.pool)
        .await?;
        if rows.len() != 1 {
            return Err(DomainError::NotFound);
        }
        rows.pop().ok_or(DomainError::NotFound)
    }

    /// Enforces the secure-image matrix, then opens the requested original or thumbnail.
    pub async fn serve(&self, actor: Option<&UserContext>, path: &str) -> DomainResult<ServedImage> {
        let image_key = key(Disk::Image, path)?;
        let mode = self.disks.mode(Disk::Image);
        let restricted = mode == StorageMode::LocalSecureRestricted;
        let canonical = original_path(image_key);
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
            let image = self.by_path(&canonical).await?;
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
                    self.repo
                        .visible_entity(actor, EntityKey::new(id, entity))
                        .await?
                        .ok_or(DomainError::NotFound)?;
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
        if !matches!(row.kind.as_str(), "gallery" | "drawio") {
            return Err(DomainError::NotFound);
        }
        self.page(actor, row.uploaded_to.ok_or(DomainError::NotFound)?, false)
            .await?;
        Ok(row)
    }

    async fn page(&self, actor: &UserContext, id: u64, update: bool) -> DomainResult<Entity> {
        let page = self
            .repo
            .visible_entity(actor, EntityKey::new(id, EntityType::Page))
            .await?
            .ok_or(DomainError::NotFound)?;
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
        actor.require(Permission::ImageCreateAll)?;
        self.page(actor, page, true).await?;
        let name = display_name(name, 1)?;
        let extension = extension(name);
        if matches!(kind, PageImageKind::Drawio) && extension != "png" {
            return Err(DomainError::Invalid("drawings must be PNG images"));
        }
        let processed = raster::process(data, &extension).await?;
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let slug = slug(stem);
        let folder = upload_folder(&format!("/uploads/images/{}", kind.name()), false);
        let secure = truthy(&SettingsRepo::new(self.repo).get("app-secure-images").await?);
        let _mutation = self.disks.image_mutation.lock().await;
        let mut unique = if secure {
            format!("{}-", nonce(16))
        } else {
            String::new()
        };
        let path = loop {
            let path = format!("{folder}/{unique}{slug}.{extension}");
            match self.disks.open(Disk::Image, &path).await {
                Err(DomainError::NotFound) => break path,
                Ok(_) => unique = nonce(if secure { 16 } else { 3 }),
                Err(error) => return Err(error),
            }
        };
        let url = self.disks.url(Disk::Image, &path)?;
        if url.chars().count() > 191 {
            return Err(DomainError::Invalid(
                "image URL is too long for the BookStack schema",
            ));
        }
        if let Err(error) = self.write_image(&path, processed).await {
            let _ = self.remove_files(&path).await;
            return Err(error);
        }
        let table = self.repo.prefix.table("images");
        let insert = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) VALUES (?,?,?,?,?,?,?,NOW(),NOW())"
        )))
        .bind(name).bind(&path).bind(url).bind(kind.name()).bind(page).bind(actor.id()).bind(actor.id())
        .execute(&self.repo.pool).await;
        let id = match insert {
            Ok(done) => done.last_insert_id() as u32,
            Err(error) => {
                let _ = self.remove_files(&path).await;
                return Err(error.into());
            }
        };
        self.details(actor, id).await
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
            if self.disks.open(Disk::Image, &path).await.is_ok() {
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
        let processed = raster::process(data, &ext).await?;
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

    /// Rebuilds the canonical thumbnail renditions for an existing image.
    pub async fn rebuild(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        let _mutation = self.disks.image_mutation.lock().await;
        let row = self.visible(actor, id).await?;
        if !self.can_update(actor, &row) {
            return Err(DomainError::Forbidden);
        }
        let bytes = self.image_data(&row).await?;
        let processed = raster::process(bytes, &extension(&row.path)).await?;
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

    async fn image_data(&self, row: &ImageRecord) -> DomainResult<Vec<u8>> {
        let mut object = self.disks.open(Disk::Image, &row.path).await?;
        let len = object.metadata().len;
        if len > raster::MAX_BYTES {
            return Err(DomainError::Invalid("image file exceeds the raster limit"));
        }
        object.prefix(len).await
    }

    /// Finds visible pages referencing an image URL for the delete confirmation.
    pub async fn usage(&self, actor: &UserContext, image: &ImageRecord) -> DomainResult<Vec<Entity>> {
        let e = self.repo.prefix.table("entities");
        let p = self.repo.prefix.table("entity_page_data");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT e.* FROM {e} e JOIN {p} p ON e.id=p.page_id WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=0 AND INSTR(p.html,"
        ));
        q.push_bind(&image.url).push(")>0");
        PermissionApplicator::new(self.repo, actor).restrict_entity_sql(&mut q);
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
        self.remove_files(&row.path).await?;
        let table = self.repo.prefix.table("images");
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&self.repo.pool)
            .await?;
        Ok(())
    }

    async fn write_image(&self, path: &str, data: raster::Processed) -> DomainResult<()> {
        self.write_variants(path, data.kind, data.thumbnail, data.scaled)
            .await?;
        self.put(path, data.kind, data.original).await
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
        self.put(&variant(path, VARIANTS[0])?, kind, thumbnail).await?;
        let scaled_key = variant(path, VARIANTS[1])?;
        if let Some(scaled) = scaled {
            self.put(&scaled_key, kind, scaled).await
        } else {
            self.disks.delete(Disk::Image, &scaled_key).await
        }
    }

    async fn remove_files(&self, path: &str) -> DomainResult<()> {
        for dir in VARIANTS {
            self.disks.delete(Disk::Image, &variant(path, dir)?).await?;
        }
        self.disks.delete(Disk::Image, path).await
    }
}

fn original_path(key: &str) -> String {
    if let Some((folder, name)) = key.rsplit_once('/')
        && let Some((original, dir)) = folder.rsplit_once('/')
        && !dir.contains('.')
        && (dir.starts_with("thumbs-") || dir.starts_with("scaled-"))
    {
        return format!("/{original}/{name}");
    }
    format!("/{key}")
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
