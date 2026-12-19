use crate::db::QueryBuilder;
use std::collections::HashMap;

use crate::db::DbConn;
use serde_json::json;
use sqlx::AssertSqlSafe;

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
    page_ids: HashMap<i64, u64>,
    drawings: HashMap<i64, i64>,
}

impl ZipImportReferences {
    fn insert(&mut self, kind: &'static str, id: Option<i64>, url: String) {
        if let Some(id) = id {
            self.urls.insert((kind, id), url);
        }
    }

    fn insert_page_id(&mut self, source_id: Option<i64>, target_id: u64) {
        if let Some(id) = source_id {
            self.page_ids.insert(id, target_id);
        }
    }

    fn rewrite(&self, input: Option<&str>) -> String {
        ZipReferenceParser::parse_references(input.unwrap_or_default(), |kind, id| {
            self.urls.get(&(kind, id)).cloned()
        })
    }

    fn rewrite_includes(&self, input: &str) -> String {
        if self.page_ids.is_empty() || !input.contains("{{@[[bsexport:page:") {
            return input.to_owned();
        }
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(pos) = rest.find("{{@[[bsexport:page:") {
            out.push_str(&rest[..pos]);
            let after_prefix = &rest[pos + "{{@[[bsexport:page:".len()..];
            if let Some(close_tok) = after_prefix.find("]]") {
                let id_part = &after_prefix[..close_tok];
                let after_tok = &after_prefix[close_tok + 2..];
                if let Some(close_inc) = after_tok.find("}}") {
                    let tail = &after_tok[..close_inc];
                    if (tail.is_empty() || (tail.starts_with('#') && !tail.contains(['\r', '\n', '}'])))
                        && let Ok(src_id) = id_part.parse::<i64>()
                        && let Some(&new_id) = self.page_ids.get(&src_id)
                    {
                        out.push_str(&format!("{{{{@{new_id}{tail}}}}}"));
                        rest = &after_tok[close_inc + 2..];
                        continue;
                    }
                }
            }
            out.push_str("{{@[[bsexport:page:");
            rest = after_prefix;
        }
        out.push_str(rest);
        out
    }

    fn rewrite_page(&self, input: Option<&str>) -> String {
        let includes_rewritten = self.rewrite_includes(input.unwrap_or_default());
        ZipReferenceParser::replace_drawing_ids(&self.rewrite(Some(&includes_rewritten)), |id| {
            self.drawings.get(&id).copied()
        })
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
    pub async fn run(&mut self, db: &mut DbConn, parent: Option<EntityKey>) -> DomainResult<ImportedEntity> {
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
                refs.insert_page_id(page.id, entity.key.id);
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
                    let html = refs.rewrite_page(page.html.as_deref());
                    let markdown = refs.rewrite_page(page.markdown.as_deref());
                    let input = PageInput {
                        editor: crate::revisions::content_editor(
                            super::php_truthy(&markdown).then_some(markdown.as_str()),
                            Some(&html),
                        ),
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
                    crate::sorting::BookSorter::new(self.repo)
                        .run_assigned_on(db, item.entity.book_id, &[key])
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

    async fn imported_entity(&self, db: &mut DbConn, key: EntityKey) -> DomainResult<ImportedEntity> {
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
            let table = self.repo.table("entity_container_data");
            let data: ContainerData = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_one(&mut *db)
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
        db: &mut DbConn,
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
            (_, true, Some(key)) if key.kind == Book => self.visible_parent(db, key).await?,
            (_, true, _) => return Err(DomainError::Invalid("Parent book required for chapter import.")),
            (_, _, Some(key)) if matches!(key.kind, Book | Chapter) => self.visible_parent(db, key).await?,
            _ => {
                return Err(DomainError::Invalid(
                    "Parent book or chapter required for page import.",
                ));
            }
        };
        if parent.is_none() && model.book.is_none() {
            return Err(DomainError::Invalid(if model.chapter.is_some() {
                "Parent book required for chapter import."
            } else {
                "Parent book or chapter required for page import."
            }));
        }
        let pages = model
            .page
            .iter()
            .chain(model.chapter.iter().flat_map(|chapter| &chapter.pages))
            .chain(model.book.iter().flat_map(book_pages));
        let mut missing = Vec::new();
        let has_pages = pages.clone().next().is_some();
        let mut needs_images = false;
        let mut needs_attachments = false;
        for page in pages {
            needs_images |= !page.images.is_empty();
            needs_attachments |= !page.attachments.is_empty();
        }
        let (books, chapters, pages) = if let Some(book) = &model.book {
            (
                self.actor.has(Permission::BookCreateAll),
                book.chapters.is_empty() || self.actor.has(Permission::ChapterCreateAll),
                !has_pages
                    || self.actor.has(Permission::PageCreateOwn)
                    || self.actor.has(Permission::PageCreateAll),
            )
        } else if let Some(parent) = &parent {
            (
                true,
                model.chapter.is_none() || access.check_on(db, parent, Permission::ChapterCreate).await?,
                !has_pages || access.check_on(db, parent, Permission::PageCreate).await?,
            )
        } else {
            (true, true, true)
        };
        for (allowed, message) in [
            (books, "You are lacking the required permissions to create books."),
            (
                chapters,
                "You are lacking the required permissions to create chapters.",
            ),
            (pages, "You are lacking the required permissions to create pages."),
            (
                !needs_images || self.actor.has(Permission::ImageCreateAll),
                "You are lacking the required permissions to create images.",
            ),
            (
                !needs_attachments || self.actor.has(Permission::AttachmentCreateAll),
                "You are lacking the required permission to create attachments.",
            ),
        ] {
            if !allowed {
                missing.push(message);
            }
        }
        if !missing.is_empty() {
            return Err(DomainError::ImportPermissions(missing));
        }
        if let Some(row) = &parent {
            let book = if row.key.kind == Book {
                row.key.id
            } else {
                row.book_id.ok_or(DomainError::NotFound)?
            };
            self.repo.require_mirror_destination(db, book, row.key).await?;
        }
        Ok(parent)
    }

    async fn visible_parent(&self, db: &mut DbConn, key: EntityKey) -> DomainResult<Option<Entity>> {
        let table = self.repo.table("entities");
        let mut query = QueryBuilder::new(format!(
            "SELECT e.* FROM {table} e WHERE e.deleted_at IS NULL AND e.id="
        ));
        query
            .push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str());
        PermissionApplicator::new(self.repo, self.actor).restrict_entity_sql(&mut query);
        query.push(" FOR UPDATE");
        Ok(query.build_query_as().fetch_optional(&mut *db).await?)
    }

    async fn container(
        &mut self,
        db: &mut DbConn,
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
            let bytes = self.file(file).await?;
            let images = ImageService::new(self.repo, self.storage);
            let extension = super::zip_import::image_extension(&bytes)
                .ok_or(DomainError::Invalid("unsupported cover image"))?;
            let cover = {
                let base = file.rsplit('/').next().unwrap_or(file);
                let name = if base.rsplit_once('.').is_some_and(|(_, ext)| {
                    ext.eq_ignore_ascii_case(extension)
                        || (extension == "jpg" && ext.eq_ignore_ascii_case("jpeg"))
                }) {
                    base.to_owned()
                } else {
                    let suffix = format!(".{extension}");
                    let stem: String = base.chars().take(191 - suffix.chars().count()).collect();
                    format!("{stem}{suffix}")
                };
                images.prepare_cover(&name, bytes).await?
            };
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
        db: &mut DbConn,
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
        db: &mut DbConn,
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
        let table = self.repo.table("entities");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,slug=?,priority=? WHERE id=? AND type='page'"
        )))
        .bind(&entity.name)
        .bind(&entity.slug)
        .bind(entity.priority)
        .bind(id)
        .execute(&mut *db)
        .await?;
        Ok(Item {
            entity,
            body: Body::Page(page),
        })
    }

    async fn entity_url(&self, db: &mut DbConn, entity: &Entity) -> DomainResult<String> {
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
        db: &mut DbConn,
        id: u64,
        page: &ZipExportPage,
        refs: &mut ZipImportReferences,
    ) -> DomainResult<()> {
        use crate::media::PageImageKind;
        let service = ImageService::new(self.repo, self.storage);
        for image in &page.images {
            let bytes = self.file(&image.file).await?;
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
            let file = if let Some(file) = attachment.file.as_deref() {
                Some((file.rsplit('/').next().unwrap_or(file), self.file(file).await?))
            } else {
                None
            };
            let external = file.is_none();
            let id = service
                .create_imported_on(
                    db,
                    self.actor,
                    (id, order as u32 + 1),
                    (&attachment.name, attachment.link.as_deref(), file),
                    &mut self.attachments,
                )
                .await?;
            // BookStack chooses direct links using the original spelling, not
            // the cleaned URL (which turns a leading // into https://).
            let direct = attachment
                .link
                .as_deref()
                .map(str::trim)
                .filter(|path| external && !path.starts_with("http"))
                .map(crate::attachments::validate_import_link)
                .transpose()?;
            let url = match direct {
                Some(link) => link,
                None => self
                    .config
                    .url(&["attachments", &id.to_string()])
                    .map_err(|_| DomainError::Storage)?
                    .into(),
            };
            refs.insert("attachment", attachment.id, url);
        }
        Ok(())
    }

    async fn file(&self, name: &str) -> DomainResult<Vec<u8>> {
        self.archive
            .file(name)
            .await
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
