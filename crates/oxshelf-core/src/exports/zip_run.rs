use std::collections::HashMap;

use serde_json::json;
use sqlx::{AssertSqlSafe, MySqlConnection};

use crate::{
    DomainError, DomainResult,
    activity::ActivityEvent,
    attachments::AttachmentService,
    auth::UserContext,
    collaboration::Tag,
    config::OxShelfConfig,
    entities::{ContainerInput, ContainerPatch, ContainerWrite},
    hooks::EntityEvent,
    media::{ImageService, MediaStorage},
    models::{ContainerData, Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
    revisions::PageInput,
};

use super::{
    ImportedEntity, ZipExportBook, ZipExportChapter, ZipExportPage, ZipExportReader, ZipExportTag,
    ZipReferenceParser,
};

#[derive(Default)]
struct ZipImportReferences {
    urls: HashMap<(&'static str, i64), String>,
    drawings: HashMap<i64, i64>,
}

impl ZipImportReferences {
    fn insert(&mut self, kind: &'static str, id: Option<i64>, url: String) {
        if let Some(id) = id {
            self.urls.insert((kind, id), url);
        }
    }

    fn rewrite(&self, input: Option<&str>) -> String {
        let rewritten = ZipReferenceParser::parse_references(input.unwrap_or_default(), |kind, id| {
            self.urls.get(&(kind, id)).cloned()
        });
        ZipReferenceParser::replace_drawing_ids(&rewritten, |id| self.drawings.get(&id).copied())
    }
}

pub(super) struct ZipImportRunner<'a> {
    pub repo: &'a Repository,
    pub storage: &'a MediaStorage,
    pub actor: &'a UserContext,
    pub config: &'a OxShelfConfig,
    pub archive: &'a ZipExportReader,
    pub images: Vec<String>,
    pub attachments: Vec<String>,
    pub activities: Vec<ActivityEvent>,
}

enum Body<'a> {
    Container(Option<i64>, Option<&'a str>),
    Page(&'a ZipExportPage),
}

struct Item<'a> {
    entity: Entity,
    body: Body<'a>,
}

impl<'a> ZipImportRunner<'a> {
    pub async fn run(
        &mut self,
        db: &mut MySqlConnection,
        parent: Option<EntityKey>,
    ) -> DomainResult<ImportedEntity> {
        use EntityType::Book;

        let archive = &self.archive.data;
        let parent = self.check_permissions(db, parent).await?;
        let mut items = Vec::new();
        if let Some(book) = &archive.book {
            let item = self
                .container(
                    db,
                    (Book, None),
                    &book.name,
                    &book.tags,
                    (book.id, book.description_html.as_deref()),
                    None,
                )
                .await?;
            let book_id = item.entity.key.id;
            items.push(item);
            let mut children: Vec<_> = book
                .chapters
                .iter()
                .map(Child::Chapter)
                .chain(book.pages.iter().map(Child::Page))
                .collect();
            children.sort_by_key(Child::priority);
            for (order, child) in children.into_iter().enumerate() {
                let priority = Some(order as u32 + 2);
                match child {
                    Child::Chapter(chapter) => {
                        self.chapter(db, book_id, chapter, &mut items, priority).await?
                    }
                    Child::Page(page) => items.push(self.page(db, book_id, None, page, priority).await?),
                }
            }
        } else if let Some(chapter) = &archive.chapter {
            let parent = parent
                .as_ref()
                .ok_or(DomainError::Invalid("Parent book required for chapter import."))?;
            self.chapter(db, parent.key.id, chapter, &mut items, None).await?;
        } else if let Some(page) = &archive.page {
            let parent = parent.as_ref().ok_or(DomainError::Invalid(
                "Parent book or chapter required for page import.",
            ))?;
            let (book_id, chapter_id) = if parent.key.kind == Book {
                (parent.key.id, None)
            } else {
                (parent.book_id.ok_or(DomainError::NotFound)?, Some(parent.key.id))
            };
            items.push(self.page(db, book_id, chapter_id, page, None).await?);
        }
        let root = items
            .first()
            .ok_or(DomainError::Invalid("invalid import root"))?
            .entity
            .key;
        let mut refs = ZipImportReferences::default();
        for item in &items {
            let entity = &item.entity;
            let source_id = match item.body {
                Body::Container(id, _) => id,
                Body::Page(page) => page.id,
            };
            refs.insert(
                entity.key.kind.as_str(),
                source_id,
                self.entity_url(db, entity).await?,
            );
            if let Body::Page(page) = item.body {
                self.page_media(db, entity.key.id, page, &mut refs).await?;
            }
        }
        for item in &items {
            let key = item.entity.key;
            match item.body {
                Body::Container(_, description) => {
                    let description = refs.rewrite(description);
                    let patch = ContainerPatch {
                        description_html: Some(&description),
                        ..Default::default()
                    };
                    self.repo
                        .store_container(db, self.actor, key, &ContainerWrite::Api(&patch), true)
                        .await?;
                }
                Body::Page(page) => {
                    let html = refs.rewrite(page.html.as_deref());
                    let markdown = refs.rewrite(page.markdown.as_deref());
                    let input = PageInput {
                        name: Some(&page.name),
                        html: Some(&html),
                        markdown: Some(if super::php_truthy(&markdown) {
                            &markdown
                        } else {
                            ""
                        }),
                        ..Default::default()
                    };
                    let draft = self.repo.page_on(db, key.id).await?;
                    let (_, activity) = self
                        .repo
                        .publish_on(db, self.actor, draft, &input, item.entity.priority)
                        .await?;
                    self.repo
                        .save_entity_tags(db, key, Some(&tags(&page.tags)))
                        .await?;
                    self.activities.push(activity);
                }
            }
        }
        // Every target must be published before the hooks resolve forward references.
        for item in items {
            let event = match item.body {
                Body::Container(..) => EntityEvent::Updated(&item.entity),
                Body::Page(_) => EntityEvent::Created(item.entity.key),
            };
            self.repo.emit_entity_event(db, event).await?;
        }
        self.imported_entity(db, root).await
    }

    async fn imported_entity(
        &self,
        db: &mut MySqlConnection,
        key: EntityKey,
    ) -> DomainResult<ImportedEntity> {
        let entity = self.repo.lock_entity(db, key).await?;
        let url = self.entity_url(db, &entity).await?;
        let path = url::Url::parse(&url)
            .map_err(|_| DomainError::Storage)?
            .path()
            .to_owned();
        let mut attributes = json!({
            "id": entity.key.id, "name": entity.name, "slug": entity.slug,
            "created_by": entity.created_by, "updated_by": entity.updated_by, "owned_by": entity.owned_by,
            "created_at": entity.created_at.map(crate::api_content::api_timestamp),
            "updated_at": entity.updated_at.map(crate::api_content::api_timestamp),
        });
        if key.kind != EntityType::Book {
            attributes["book_id"] = json!(entity.book_id);
            attributes["priority"] = json!(entity.priority);
        }
        if key.kind == EntityType::Page {
            let page = self.repo.page_on(db, key.id).await?;
            attributes["chapter_id"] = json!(entity.chapter_id.unwrap_or(0));
            attributes["draft"] = json!(page.draft);
            attributes["template"] = json!(page.template);
            attributes["editor"] = json!(page.editor);
            attributes["revision_count"] = json!(page.revision_count);
        } else {
            let table = self.repo.prefix.table("entity_container_data");
            let data: ContainerData = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_one(db)
            .await?;
            attributes["description"] = json!(data.description);
            attributes["default_template_id"] = json!(data.default_template_id);
            if key.kind == EntityType::Book {
                attributes["image_id"] = json!(data.image_id);
                attributes["sort_rule_id"] = json!(data.sort_rule_id);
            }
        }
        Ok(ImportedEntity { path, attributes })
    }

    async fn check_permissions(
        &self,
        db: &mut MySqlConnection,
        parent: Option<EntityKey>,
    ) -> DomainResult<Option<Entity>> {
        use EntityType::{Book, Chapter};
        let model = &self.archive.data;
        let access = PermissionApplicator::new(self.repo, self.actor);
        let parent = match (model.book.is_some(), model.chapter.is_some(), parent) {
            (true, _, None) => None,
            (true, _, Some(_)) => {
                return Err(DomainError::Invalid(
                    "Must not have a parent set for a Book import.",
                ));
            }
            (_, true, Some(key)) if key.kind == Book => Some(self.repo.lock_entity(db, key).await?),
            (_, true, _) => return Err(DomainError::Invalid("Parent book required for chapter import.")),
            (_, _, Some(key)) if matches!(key.kind, Book | Chapter) => {
                Some(self.repo.lock_entity(db, key).await?)
            }
            _ => {
                return Err(DomainError::Invalid(
                    "Parent book or chapter required for page import.",
                ));
            }
        };
        let pages = model
            .page
            .iter()
            .chain(model.chapter.iter().flat_map(|chapter| &chapter.pages))
            .chain(model.book.iter().flat_map(book_pages));
        if let Some(book) = &model.book {
            self.actor.require(Permission::BookCreateAll).map_err(|_| {
                DomainError::Invalid("You are lacking the required permissions to create books.")
            })?;
            if !book.chapters.is_empty() {
                self.actor.require(Permission::ChapterCreateAll).map_err(|_| {
                    DomainError::Invalid("You are lacking the required permissions to create chapters.")
                })?;
            }
            if pages.clone().next().is_some() && !self.actor.has(Permission::PageCreateOwn) {
                self.actor.require(Permission::PageCreateAll).map_err(|_| {
                    DomainError::Invalid("You are lacking the required permissions to create pages.")
                })?;
            }
        }
        if let Some(parent) = &parent {
            access.require(db, parent, Permission::View).await?;
            if model.chapter.is_some() {
                access.require(db, parent, Permission::ChapterCreate).await?;
            }
            if pages.clone().next().is_some() {
                access.require(db, parent, Permission::PageCreate).await?;
            }
        }
        for page in pages {
            if !page.images.is_empty() {
                self.actor.require(Permission::ImageCreateAll).map_err(|_| {
                    DomainError::Invalid("You are lacking the required permissions to create images.")
                })?;
            }
            if !page.attachments.is_empty() {
                self.actor.require(Permission::AttachmentCreateAll).map_err(|_| {
                    DomainError::Invalid("You are lacking the required permission to create attachments.")
                })?;
            }
        }
        Ok(parent)
    }

    async fn container(
        &mut self,
        db: &mut MySqlConnection,
        (kind, book): (EntityType, Option<u64>),
        name: &str,
        labels: &[ZipExportTag],
        (source_id, description): (Option<i64>, Option<&'a str>),
        priority: Option<u32>,
    ) -> DomainResult<Item<'a>> {
        let input = ContainerInput {
            name,
            tags: Some(tags(labels)),
            ..Default::default()
        };
        let (id, activity) = self
            .repo
            .insert_container_on(
                db,
                self.actor,
                (kind, book),
                ContainerWrite::Full(&input),
                (None, priority),
            )
            .await?;
        self.activities.push(activity);
        let key = EntityKey::new(id, kind);
        if kind == EntityType::Book
            && let Some(file) = self
                .archive
                .data
                .book
                .as_ref()
                .and_then(|book| book.cover.as_deref())
        {
            let bytes = self.file(file)?;
            let images = ImageService::new(self.repo, self.storage);
            let extension = super::zip_import::image_extension(&bytes)
                .ok_or(DomainError::Invalid("unsupported cover image"))?;
            let cover = images.prepare_cover(&format!("cover.{extension}"), bytes).await?;
            images
                .change_cover_on(db, self.actor, key, Some(cover), &mut self.images)
                .await?;
        }
        Ok(Item {
            entity: self.repo.lock_entity(db, key).await?,
            body: Body::Container(source_id, description),
        })
    }

    async fn chapter(
        &mut self,
        db: &mut MySqlConnection,
        book: u64,
        chapter: &'a ZipExportChapter,
        items: &mut Vec<Item<'a>>,
        priority: Option<u32>,
    ) -> DomainResult<()> {
        let item = self
            .container(
                db,
                (EntityType::Chapter, Some(book)),
                &chapter.name,
                &chapter.tags,
                (chapter.id, chapter.description_html.as_deref()),
                priority,
            )
            .await?;
        let id = item.entity.key.id;
        items.push(item);
        let mut pages: Vec<_> = chapter.pages.iter().collect();
        pages.sort_by_key(|page| page.priority.unwrap_or(0));
        for (order, page) in pages.into_iter().enumerate() {
            items.push(self.page(db, book, Some(id), page, Some(order as u32)).await?);
        }
        Ok(())
    }

    async fn page(
        &self,
        db: &mut MySqlConnection,
        book: u64,
        chapter: Option<u64>,
        page: &'a ZipExportPage,
        priority: Option<u32>,
    ) -> DomainResult<Item<'a>> {
        let id = self
            .repo
            .insert_page_draft_on(db, self.actor, (book, chapter), ("", ""))
            .await?;
        let mut entity = self.repo.page_on(db, id).await?.entity;
        self.repo.rename(db, &mut entity, &page.name).await?;
        entity.priority = Some(match priority {
            Some(priority) => priority,
            None => self.repo.next_priority(db, book, chapter).await?,
        });
        let table = self.repo.prefix.table("entities");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,slug=?,priority=? WHERE id=? AND type='page'"
        )))
        .bind(&entity.name)
        .bind(&entity.slug)
        .bind(entity.priority)
        .bind(id)
        .execute(db)
        .await?;
        Ok(Item {
            entity,
            body: Body::Page(page),
        })
    }

    async fn entity_url(&self, db: &mut MySqlConnection, entity: &Entity) -> DomainResult<String> {
        let result = if entity.key.kind == EntityType::Book {
            self.config.url(&["books", &entity.slug])
        } else {
            let book = self
                .repo
                .lock_entity(
                    db,
                    EntityKey::new(entity.book_id.ok_or(DomainError::NotFound)?, EntityType::Book),
                )
                .await?;
            self.config
                .url(&["books", &book.slug, entity.key.kind.as_str(), &entity.slug])
        };
        result.map(Into::into).map_err(|_| DomainError::Storage)
    }

    async fn page_media(
        &mut self,
        db: &mut MySqlConnection,
        id: u64,
        page: &ZipExportPage,
        refs: &mut ZipImportReferences,
    ) -> DomainResult<()> {
        use crate::media::PageImageKind;
        let service = ImageService::new(self.repo, self.storage);
        for image in &page.images {
            let bytes = self.file(&image.file)?;
            let extension = super::zip_import::image_extension(&bytes)
                .ok_or(DomainError::Invalid("unsupported imported image"))?;
            let kind = if image.r#type == "drawio" {
                PageImageKind::Drawio
            } else {
                PageImageKind::Gallery
            };
            let (id, url) = service
                .create_imported_on(
                    db,
                    self.actor,
                    id,
                    kind,
                    (&image.name, extension, bytes),
                    &mut self.images,
                )
                .await?;
            refs.insert("image", image.id, url);
            if image.r#type == "drawio"
                && let Some(old) = image.id
            {
                refs.drawings.insert(old, i64::from(id));
            }
        }
        let service = AttachmentService::new(self.repo, self.storage);
        for (order, attachment) in page.attachments.iter().enumerate() {
            let file = attachment
                .file
                .as_deref()
                .map(|file| Ok::<_, DomainError>((file.rsplit('/').next().unwrap_or(file), self.file(file)?)))
                .transpose()?;
            let id = service
                .create_imported_on(
                    db,
                    self.actor,
                    (id, order as u32 + 1),
                    (&attachment.name, attachment.link.as_deref(), file),
                    &mut self.attachments,
                )
                .await?;
            let url = self
                .config
                .url(&["attachments", &id.to_string()])
                .map_err(|_| DomainError::Storage)?;
            refs.insert("attachment", attachment.id, url.into());
        }
        Ok(())
    }

    fn file(&self, name: &str) -> DomainResult<Vec<u8>> {
        self.archive
            .file(name)
            .map(<[u8]>::to_vec)
            .ok_or(DomainError::Invalid("missing imported file"))
    }
}

enum Child<'a> {
    Chapter(&'a ZipExportChapter),
    Page(&'a ZipExportPage),
}

impl Child<'_> {
    fn priority(&self) -> i64 {
        match self {
            Self::Chapter(chapter) => chapter.priority,
            Self::Page(page) => page.priority,
        }
        .unwrap_or(0)
    }
}

fn book_pages(book: &ZipExportBook) -> impl Iterator<Item = &ZipExportPage> + Clone {
    book.pages
        .iter()
        .chain(book.chapters.iter().flat_map(|chapter| &chapter.pages))
}

fn tags(tags: &[ZipExportTag]) -> Vec<Tag> {
    tags.iter()
        .map(|tag| Tag {
            name: tag.name.clone(),
            value: tag.value.clone().unwrap_or_default(),
        })
        .collect()
}
