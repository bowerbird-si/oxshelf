use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Cursor, Write},
    sync::LazyLock,
};

use regex::Regex;
use url::Url;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::{
    ExportDocument, ExportFormat, ExportFormatter, ZipExportAttachment, ZipExportBook, ZipExportChapter,
    ZipExportEnvelope, ZipExportImage, ZipExportInstance, ZipExportPage, ZipExportTag,
    formatter::{ExportRoot, app_base, app_link, description_html, object_bytes},
};
use crate::{
    DomainError, DomainResult,
    attachments::AttachmentService,
    collaboration::TagRepo,
    entities::{BookContent, ChapterContents, SlugHistory},
    media::{ImageService, StoredObject},
    models::{Entity, EntityKey, EntityType, Page},
    references::PageIncludeParser,
    settings::SettingsRepo,
};

const ARCHIVE_CAP: u64 = 128 * 1024 * 1024;
static LINKS: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:https?://|//)[^\s<>"'()=?#]+|/(?:[a-z0-9._%~-]+/)*(?:books|link|attachments|uploads/images)/[^\s<>"'()=?#]+"#).ok()
});

impl ExportFormatter<'_> {
    /// Encodes the authorized ZIP snapshot as a BookStack archive.
    ///
    /// ```no_run
    /// # async fn example(formatter: &oxshelf_core::exports::ExportFormatter<'_>, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::exports::ExportFormat;
    /// let export = formatter.load(key, ExportFormat::Zip).await?;
    /// let bytes = formatter.zip(&export).await?;
    /// assert!(bytes.starts_with(b"PK"));
    /// # Ok(())
    /// # }
    /// ```
    pub async fn zip(&self, doc: &ExportDocument) -> DomainResult<Vec<u8>> {
        if doc.format != ExportFormat::Zip {
            return Err(DomainError::Invalid("not a ZIP export"));
        }
        let mut builder = ZipExportBuilder {
            formatter: self,
            base: app_base(self.config).ok_or(DomainError::Storage)?,
            keys: HashSet::new(),
            paths: HashMap::new(),
            attachments: HashSet::new(),
            images: HashMap::new(),
            page_images: HashMap::new(),
            files: BTreeMap::new(),
            remaining: ARCHIVE_CAP,
        };
        builder.register_tree(&doc.root).await?;
        let timestamp = jiff::Timestamp::now().to_string();
        let instance = ZipExportInstance {
            id: SettingsRepo::new(self.repo)
                .get("instance-id")
                .await?
                .as_str()
                .unwrap_or("")
                .into(),
            version: format!("v{}", env!("CARGO_PKG_VERSION")),
        };
        let mut envelope = match &doc.root {
            ExportRoot::Book(book, tree) => {
                let mut chapters = Vec::new();
                let mut pages = Vec::new();
                for child in &tree.items {
                    match child {
                        BookContent::Chapter(chapter) => chapters.push(builder.chapter(chapter).await?),
                        BookContent::Page(page) => pages.push(builder.page(page).await?),
                    }
                }
                let images = ImageService::new(self.repo, self.disks);
                let cover = if let Some(id) = book.data.image_id
                    && let Some(row) = images.api_cover(book.entity.key, id).await?
                    && let Ok(image) = images.serve(Some(self.actor), &row.path).await
                {
                    Some(
                        builder
                            .file("image", id, extension(&row.path), image.object)
                            .await?,
                    )
                } else {
                    None
                };
                ZipExportEnvelope::for_book(
                    timestamp,
                    instance,
                    ZipExportBook {
                        id: archive_id(book.entity.key.id),
                        name: book.entity.name.clone(),
                        description_html: Some(description_html(&book.data).into_owned()),
                        tags: builder.tags(book.entity.key).await?,
                        cover,
                        chapters,
                        pages,
                    },
                )
            }
            ExportRoot::Chapter(chapter) => {
                ZipExportEnvelope::for_chapter(timestamp, instance, builder.chapter(chapter).await?)
            }
            ExportRoot::Page(page) => {
                ZipExportEnvelope::for_page(timestamp, instance, builder.page(page).await?)
            }
        };

        // Resolve links only after every entity and attachment is registered.
        let (pages, descriptions) = bodies(&mut envelope);
        for page in pages {
            let owner = page.id.and_then(|id| u64::try_from(id).ok());
            for content in [&mut page.html, &mut page.markdown].into_iter().flatten() {
                *content = builder.rewrite(content, owner).await?;
            }
        }
        for content in descriptions {
            *content = builder.rewrite(content, None).await?;
        }
        let (pages, _) = bodies(&mut envelope);
        for page in pages {
            if let Some(id) = page.id.and_then(|id| u64::try_from(id).ok()) {
                page.images = builder.page_images.remove(&id).unwrap_or_default();
            }
        }
        tokio::task::spawn_blocking(move || write_zip(&envelope, builder.files))
            .await
            .map_err(|_| DomainError::Storage)?
    }
}

struct ZipExportBuilder<'a> {
    formatter: &'a ExportFormatter<'a>,
    base: Url,
    keys: HashSet<EntityKey>,
    paths: HashMap<String, EntityKey>,
    attachments: HashSet<u32>,
    images: HashMap<u32, String>,
    page_images: HashMap<u64, Vec<ZipExportImage>>,
    files: BTreeMap<String, Vec<u8>>,
    remaining: u64,
}

impl ZipExportBuilder<'_> {
    fn register(&mut self, entity: &Entity, book_slug: &str) {
        let key = entity.key;
        self.keys.insert(key);
        let path = match key.kind {
            EntityType::Book => format!("/books/{book_slug}"),
            EntityType::Page | EntityType::Chapter => {
                format!("/books/{book_slug}/{}/{}", key.kind.as_str(), entity.slug)
            }
            _ => return,
        };
        self.paths.insert(path, key);
        if key.kind == EntityType::Page {
            self.paths.insert(format!("/link/{}", key.id), key);
        }
    }

    async fn register_tree(&mut self, root: &ExportRoot) -> DomainResult<()> {
        match root {
            ExportRoot::Book(book, tree) => {
                let slug = &book.entity.slug;
                self.register(&book.entity, slug);
                for child in &tree.items {
                    match child {
                        BookContent::Chapter(ch) => self.register_chapter(ch, slug),
                        BookContent::Page(page) => self.register(&page.entity, slug),
                    }
                }
            }
            ExportRoot::Chapter(ch) => {
                let slug = self.book_slug(&ch.chapter.entity).await?;
                self.register_chapter(ch, &slug);
            }
            ExportRoot::Page(page) => {
                let slug = self.book_slug(&page.entity).await?;
                self.register(&page.entity, &slug);
            }
        }
        Ok(())
    }

    async fn book_slug(&self, entity: &Entity) -> DomainResult<String> {
        let repo = self.formatter.repo;
        Ok(repo
            .book_slug(&mut *repo.pool.acquire().await?, entity.book_id)
            .await?
            .unwrap_or_default())
    }

    fn register_chapter(&mut self, chapter: &ChapterContents, book_slug: &str) {
        self.register(&chapter.chapter.entity, book_slug);
        for page in &chapter.pages {
            self.register(&page.entity, book_slug);
        }
    }

    async fn tags(&self, key: EntityKey) -> DomainResult<Vec<ZipExportTag>> {
        let tags = TagRepo::new(self.formatter.repo)
            .for_entity(self.formatter.actor, key)
            .await?;
        Ok(tags
            .into_iter()
            .map(|tag| ZipExportTag {
                name: tag.name,
                value: Some(tag.value),
            })
            .collect())
    }

    async fn chapter(&mut self, chapter: &ChapterContents) -> DomainResult<ZipExportChapter> {
        let mut pages = Vec::new();
        for page in &chapter.pages {
            pages.push(self.page(page).await?);
        }
        let ch = &chapter.chapter;
        Ok(ZipExportChapter {
            id: archive_id(ch.entity.key.id),
            name: ch.entity.name.clone(),
            description_html: Some(description_html(&ch.data).into_owned()),
            priority: ch.entity.priority.map(i64::from),
            tags: self.tags(ch.entity.key).await?,
            pages,
        })
    }

    async fn page(&mut self, page: &Page) -> DomainResult<ZipExportPage> {
        let key = page.entity.key;
        let service = AttachmentService::new(self.formatter.repo, self.formatter.disks);
        let attachments = match service.list(self.formatter.actor, key.id).await {
            Ok(rows) => rows,
            Err(DomainError::NotFound | DomainError::Forbidden) => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut exported = Vec::new();
        for row in attachments {
            let (link, file) = if row.external {
                let Some(url) = row.external_url() else { continue };
                (Some(url), None)
            } else {
                let object = service.api_object(&row).await?;
                (
                    None,
                    Some(self.file("attachment", row.id, &row.extension, object).await?),
                )
            };
            self.attachments.insert(row.id);
            exported.push(ZipExportAttachment {
                id: Some(i64::from(row.id)),
                name: row.name,
                link,
                file,
            });
        }
        Ok(ZipExportPage {
            id: archive_id(key.id),
            name: page.entity.name.clone(),
            html: Some(
                PageIncludeParser::new(self.formatter.repo, self.formatter.actor)
                    .render(page)
                    .await?,
            ),
            markdown: super::php_truthy(&page.markdown).then(|| page.markdown.clone()),
            priority: page.entity.priority.map(i64::from),
            tags: self.tags(key).await?,
            attachments: exported,
            images: Vec::new(),
        })
    }

    async fn file(&mut self, kind: &str, id: u32, ext: &str, object: StoredObject) -> DomainResult<String> {
        let ext = if !ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|c| c.is_ascii_alphanumeric()) {
            ext
        } else {
            "bin"
        };
        let name = format!("{kind}-{id}.{ext}");
        if !self.files.contains_key(&name) {
            let bytes = object_bytes(object, self.remaining).await?;
            self.remaining -= bytes.len() as u64;
            self.files.insert(name.clone(), bytes);
        }
        Ok(name)
    }

    async fn rewrite(&mut self, content: &str, page: Option<u64>) -> DomainResult<String> {
        let Some(pattern) = LINKS.as_ref() else {
            return Ok(content.to_owned());
        };
        let mut out = String::new();
        let mut previous = 0;
        for link in pattern.find_iter(content) {
            out.push_str(&content[previous..link.start()]);
            let replacement = self.reference(link.as_str(), page).await?;
            out.push_str(replacement.as_deref().unwrap_or(link.as_str()));
            previous = link.end();
        }
        out.push_str(&content[previous..]);
        Ok(out)
    }

    async fn reference(&mut self, link: &str, page: Option<u64>) -> DomainResult<Option<String>> {
        let Some(url) = app_link(&self.base, link) else {
            return Ok(None);
        };
        if self.formatter.disks.image_url_path(&url).is_ok() {
            return self.image_reference(&url, page).await;
        }
        if url.origin() != self.base.origin() || !url.username().is_empty() || url.password().is_some() {
            return Ok(None);
        }
        let Some(path) = url.path().strip_prefix(self.base.path().trim_end_matches('/')) else {
            return Ok(None);
        };
        let Ok(path) = percent_encoding::percent_decode_str(path).decode_utf8() else {
            return Ok(None);
        };
        let path = path.trim_end_matches('/');
        if let Some(key) = self.paths.get(path) {
            return Ok(Some(token(key.kind.as_str(), key.id)));
        }
        if let Some(id) = path
            .strip_prefix("/attachments/")
            .and_then(|path| path.trim_end_matches("/download").parse::<u32>().ok())
        {
            return Ok(self.attachments.contains(&id).then(|| token("attachment", id)));
        }
        let parts = path.split('/').collect::<Vec<_>>();
        let (kind, slug, book) = match parts.as_slice() {
            ["", "books", slug] => (EntityType::Book, *slug, None),
            ["", "books", book, "chapter", slug] => (EntityType::Chapter, *slug, Some(*book)),
            ["", "books", book, "page", slug] => (EntityType::Page, *slug, Some(*book)),
            _ => return Ok(None),
        };
        let old = SlugHistory::new(self.formatter.repo)
            .lookup_entity_id_using_slugs(self.formatter.actor, kind, slug, book)
            .await?;
        Ok(old
            .filter(|id| self.keys.contains(&EntityKey::new(*id, kind)))
            .map(|id| token(kind.as_str(), id)))
    }

    async fn image_reference(&mut self, url: &Url, page: Option<u64>) -> DomainResult<Option<String>> {
        let images = ImageService::new(self.formatter.repo, self.formatter.disks);
        let row = match images.export_image_record(url).await {
            Ok(image) => image,
            Err(DomainError::NotFound | DomainError::Forbidden) => return Ok(None),
            Err(error) => return Err(error),
        };
        if let Some(reference) = self.images.get(&row.id) {
            return Ok(Some(reference.clone()));
        }
        let owner = row
            .uploaded_to
            .filter(|id| self.keys.contains(&EntityKey::new(*id, EntityType::Page)));
        let Some(destination) = owner.or(page) else {
            return Ok(None);
        };
        let image = match images.serve(Some(self.formatter.actor), &row.path).await {
            Ok(image) => image,
            Err(DomainError::NotFound | DomainError::Forbidden) => return Ok(None),
            Err(error) => return Err(error),
        };
        let file = self
            .file("image", row.id, extension(&row.path), image.object)
            .await?;
        self.page_images
            .entry(destination)
            .or_default()
            .push(ZipExportImage {
                id: Some(i64::from(row.id)),
                name: row.name,
                file,
                r#type: row.kind,
            });
        let reference = token("image", row.id);
        self.images.insert(row.id, reference.clone());
        Ok(Some(reference))
    }
}

fn token(kind: &str, id: impl std::fmt::Display) -> String {
    format!("[[bsexport:{kind}:{id}]]")
}

fn archive_id(id: u64) -> Option<i64> {
    i64::try_from(id).ok()
}

fn extension(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map_or("", |(_, ext)| ext)
}

fn bodies(envelope: &mut ZipExportEnvelope) -> (Vec<&mut ZipExportPage>, Vec<&mut String>) {
    fn chapter<'a>(
        ch: &'a mut ZipExportChapter,
        pages: &mut Vec<&'a mut ZipExportPage>,
        desc: &mut Vec<&'a mut String>,
    ) {
        pages.extend(&mut ch.pages);
        desc.extend(ch.description_html.as_mut());
    }

    let mut pages = Vec::new();
    let mut desc = Vec::new();
    pages.extend(envelope.page.as_mut());
    if let Some(ch) = &mut envelope.chapter {
        chapter(ch, &mut pages, &mut desc);
    }
    if let Some(book) = &mut envelope.book {
        pages.extend(&mut book.pages);
        for ch in &mut book.chapters {
            chapter(ch, &mut pages, &mut desc);
        }
        desc.extend(book.description_html.as_mut());
    }
    (pages, desc)
}

fn write_zip(envelope: &ZipExportEnvelope, files: BTreeMap<String, Vec<u8>>) -> DomainResult<Vec<u8>> {
    let json = serde_json::to_vec(envelope).map_err(|_| DomainError::Storage)?;
    if json.len() as u64 > ARCHIVE_CAP {
        return Err(DomainError::Invalid("archive metadata exceeds its byte limit"));
    }
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("data.json", options)
        .map_err(|_| DomainError::Storage)?;
    zip.write_all(&json).map_err(|_| DomainError::Storage)?;
    zip.add_directory("files/", SimpleFileOptions::default())
        .map_err(|_| DomainError::Storage)?;
    for (name, bytes) in files {
        zip.start_file(format!("files/{name}"), options)
            .map_err(|_| DomainError::Storage)?;
        zip.write_all(&bytes).map_err(|_| DomainError::Storage)?;
    }
    Ok(zip.finish().map_err(|_| DomainError::Storage)?.into_inner())
}
