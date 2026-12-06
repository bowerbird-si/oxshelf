//! Wiki hierarchy, scoped slugs, canonical links and visible entity queries.

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::{Book, Chapter, Entity, EntityKey, EntityType, Page, Shelf},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    repository::Repository,
};
use rand::distr::{Alphanumeric, SampleString};
use sqlx::{AssertSqlSafe, FromRow, MySql, MySqlConnection, QueryBuilder, mysql::MySqlRow};
use std::collections::{HashMap, HashSet};

/// Generates scoped URL slugs.
pub struct SlugGenerator<'a>(pub(crate) &'a Repository);

impl<'a> SlugGenerator<'a> {
    /// Associates the generator with a repository namespace.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Converts a display name to a slug base before collision checking.
    ///
    /// ```
    /// use oxshelf_core::entities::SlugGenerator;
    /// assert_eq!(SlugGenerator::slugify("À propos @ Work"), "a-propos-at-work");
    /// ```
    pub fn slugify(name: &str) -> String {
        let ascii = deunicode::deunicode(name);
        let mut slug = String::new();
        let mut separator = false;
        for c in ascii.chars() {
            if c.is_ascii_alphanumeric() {
                if separator && !slug.is_empty() {
                    slug.push('-');
                }
                separator = false;
                slug.push(c.to_ascii_lowercase());
            } else if c == '@' {
                if !slug.is_empty() {
                    slug.push('-');
                }
                slug.push_str("at");
                separator = true;
            } else if c.is_ascii_whitespace() || matches!(c, '-' | '_') {
                separator = true;
            }
        }
        if slug.is_empty() {
            format!("{:05x}", rand::random_range(0..0x10_0000u32))
        } else {
            slug
        }
    }

    /// Suggests an available entity slug. Mutations select the final slug in their transaction.
    pub async fn for_entity(
        &self,
        kind: EntityType,
        book_id: Option<u64>,
        name: &str,
    ) -> DomainResult<String> {
        let mut conn = self.0.pool.acquire().await?;
        self.entity_slug(&mut conn, kind, book_id, name, None).await
    }

    pub(crate) async fn entity_slug(
        &self,
        db: &mut MySqlConnection,
        kind: EntityType,
        book_id: Option<u64>,
        name: &str,
        except: Option<u64>,
    ) -> DomainResult<String> {
        let table = self.0.prefix.table("entities");
        let base = Self::slugify(name);
        let book = if matches!(kind, EntityType::Page | EntityType::Chapter) {
            book_id
        } else {
            None
        };
        let mut slug = candidate(&base, "", 191);
        for _ in 0..64 {
            let exists: bool = sqlx::query_scalar(AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE type=? AND book_id<=>? AND slug=? AND deleted_at IS NULL AND (? IS NULL OR id<>?))")))
                .bind(kind.as_str()).bind(book).bind(&slug).bind(except).bind(except).fetch_one(&mut *db).await?;
            if !exists {
                return Ok(slug);
            }
            slug = candidate(&slug, &suffix(), 191);
        }
        Err(DomainError::Invalid("could not allocate a unique entity slug"))
    }

    pub(crate) async fn user_slug(
        &self,
        db: &mut MySqlConnection,
        name: &str,
        except: Option<u32>,
    ) -> DomainResult<String> {
        let table = self.0.prefix.table("users");
        let mut slug = candidate(&Self::slugify(name), "", 180);
        for _ in 0..64 {
            let exists: bool = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT 1 FROM {table} WHERE slug=? AND (? IS NULL OR id<>?))"
            )))
            .bind(&slug)
            .bind(except)
            .bind(except)
            .fetch_one(&mut *db)
            .await?;
            if !exists {
                return Ok(slug);
            }
            slug = candidate(&slug, &suffix(), 180);
        }
        Err(DomainError::Invalid("could not allocate a unique user slug"))
    }
}

fn suffix() -> String {
    format!("-{}", Alphanumeric.sample_string(&mut rand::rng(), 3))
}

fn candidate(base: &str, suffix: &str, max: usize) -> String {
    format!(
        "{}{suffix}",
        base.chars()
            .take(max - suffix.len())
            .collect::<String>()
            .trim_end_matches('-')
    )
}

/// Settings for stored HTML and page revision retention.
///
/// ```
/// use oxshelf_core::entities::ContentOptions;
/// assert_eq!(ContentOptions::default().revision_limit, Some(100));
/// ```
#[derive(Clone, Copy)]
pub struct ContentOptions {
    /// Run incoming HTML through the published purifier before storage.
    pub filtering: bool,
    /// Number of recent published versions retained, or unlimited.
    pub revision_limit: Option<u32>,
}

impl Default for ContentOptions {
    fn default() -> Self {
        Self {
            filtering: true,
            revision_limit: Some(100),
        }
    }
}

impl ContentOptions {
    /// Reads `APP_CONTENT_FILTERING` and `REVISION_LIMIT` from the merged app configuration.
    pub fn from_config(config: &crate::config::OxShelfConfig) -> Self {
        let defaults = Self::default();
        Self {
            filtering: config
                .get("APP_CONTENT_FILTERING")
                .map_or(defaults.filtering, |value| {
                    !matches!(
                        value.to_ascii_lowercase().as_str(),
                        "" | "false" | "(false)" | "0"
                    )
                }),
            revision_limit: match config.get("REVISION_LIMIT") {
                Some("false" | "(false)") => None,
                Some(value) => value.parse().ok().or(defaults.revision_limit),
                None => defaults.revision_limit,
            },
        }
    }

    /// Sanitizes HTML and extracts textual content without interpreting markup as executable code.
    pub fn prepare(self, input: &str) -> DomainResult<(String, String)> {
        let html = if self.filtering {
            wiki_purifier()?.clean(input, None)?
        } else {
            input.to_owned()
        };
        Ok((plain_text(&html), html))
    }
}

fn wiki_purifier() -> Result<&'static laravel_rust_purifier::Purifier, laravel_rust_purifier::PurifierError> {
    use laravel_rust_purifier::{DirectiveMap, Purifier, PurifierConfig, PurifierError};
    use serde_json::json;
    use std::sync::OnceLock;
    static PURIFIER: OnceLock<Result<Purifier, PurifierError>> = OnceLock::new();
    PURIFIER.get_or_init(|| {
        // The published default is for short rich-text fields, not wiki markup.
        // Set a declarative policy; the purifier still owns parsing and all value validation.
        let policy = DirectiveMap::from_iter([
            ("HTML.Doctype".into(), json!("HTML 4.01 Transitional")),
            ("HTML.Allowed".into(), json!(concat!(
                "a[href|title|rel],abbr[title],b,blockquote[cite],br,caption,code[class],col[span],colgroup[span],",
                "dd,del,details[open],div[class|id|style],dl,dt,em,figcaption,figure[class],",
                "h1[id],h2[id],h3[id],h4[id],h5[id],h6[id],hr,i,img[src|alt|width|height|title],ins,kbd,",
                "li[value],mark,ol[start|reversed],p[id|style],pre[class|id],q[cite],s,samp,small,",
                "span[class|style],strong,sub,summary,sup,table[class|style],tbody,td[colspan|rowspan|style],",
                "tfoot,th[colspan|rowspan|scope|style],thead,tr,u,ul,var"
            ))),
            ("Attr.EnableID".into(), json!(true)),
            ("CSS.AllowedProperties".into(), json!(["color","background-color","font-weight","font-style","text-decoration","text-align","padding-left"])),
        ]);
        Purifier::new(Some(PurifierConfig::default().with_profile("default", policy)))
    }).as_ref().map_err(Clone::clone)
}

fn plain_text(html: &str) -> String {
    use html5ever::tokenizer::{
        BufferQueue, CharacterTokens, EndTag, StartTag, TagToken, Token, TokenSink, TokenSinkResult,
        Tokenizer, states::RawKind,
    };
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct TextSink {
        text: RefCell<String>,
        raw: Cell<bool>,
        templates: Cell<usize>,
    }

    impl TokenSink for TextSink {
        type Handle = ();

        fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<()> {
            match token {
                CharacterTokens(text) if !self.raw.get() && self.templates.get() == 0 => {
                    self.text.borrow_mut().push_str(&text);
                }
                TagToken(tag) => {
                    let name: &str = &tag.name;
                    match (tag.kind, name) {
                        (StartTag, "script" | "style") => {
                            self.raw.set(true);
                            return TokenSinkResult::RawData(if name == "script" {
                                RawKind::ScriptData
                            } else {
                                RawKind::Rawtext
                            });
                        }
                        (EndTag, "script" | "style") => self.raw.set(false),
                        (StartTag, "template") => self.templates.set(self.templates.get().saturating_add(1)),
                        (EndTag, "template") => self.templates.set(self.templates.get().saturating_sub(1)),
                        (StartTag, _)
                            if self.templates.get() == 0
                                && !matches!(
                                    name,
                                    "a" | "b"
                                        | "i"
                                        | "u"
                                        | "strong"
                                        | "em"
                                        | "small"
                                        | "sup"
                                        | "sub"
                                        | "span"
                                        | "div"
                                        | "code"
                                ) =>
                        {
                            self.text.borrow_mut().push('\n')
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }

    // Tokenize for search text only. All rendered HTML comes from the purifier.
    let input = BufferQueue::default();
    input.push_back(html.into());
    let tokenizer = Tokenizer::new(TextSink::default(), Default::default());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    let mut previous_newline = false;
    tokenizer
        .sink
        .text
        .into_inner()
        .trim()
        .chars()
        .filter(|&c| {
            let repeated = previous_newline && c == '\n';
            previous_newline = c == '\n';
            !repeated
        })
        .collect()
}

/// Full input for a shelf, book or chapter.
#[derive(Default)]
pub struct ContainerInput<'a> {
    /// Display name.
    pub name: &'a str,
    /// Rich description.
    pub description_html: &'a str,
    /// Default page template, if any.
    pub default_template_id: Option<u64>,
    /// Optional cover image.
    pub image_id: Option<u32>,
    /// Optional sorting rule.
    pub sort_rule_id: Option<u32>,
}

/// A visible chapter and its visible pages.
pub struct ChapterContents {
    /// The chapter header.
    pub chapter: Chapter,
    /// Pages in priority order.
    pub pages: Vec<Page>,
}

/// One root item in a book's ordered table of contents.
pub enum BookContent {
    /// Chapter and visible children.
    Chapter(ChapterContents),
    /// A page without a visible chapter.
    Page(Page),
}

/// Visible contents of a book.
pub struct BookContents {
    /// Root items ordered by priority.
    pub items: Vec<BookContent>,
}

/// A page with the current slug of its containing book.
pub struct PageLink {
    /// Visible page record.
    pub page: Page,
    /// Parent book URL slug.
    pub book_slug: String,
}

/// Historical URL lookup within one namespace.
pub struct SlugHistory<'a>(&'a Repository);

impl<'a> SlugHistory<'a> {
    /// Associates historical URL operations with a repository.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Finds the newest visible, non-draft match for the historical URL.
    pub async fn lookup_entity_id_using_slugs(
        &self,
        user: &UserContext,
        kind: EntityType,
        slug: &str,
        parent_slug: Option<&str>,
    ) -> DomainResult<Option<u64>> {
        let history = self.0.prefix.table("slug_history");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT r.entity_id FROM (SELECT id,sluggable_id AS entity_id,sluggable_type AS entity_type,slug,parent_slug FROM {history}) r WHERE r.entity_type="
        ));
        q.push_bind(kind.as_str()).push(" AND r.slug=").push_bind(slug);
        if let Some(parent_slug) = parent_slug.filter(|s| !s.is_empty()) {
            q.push(" AND r.parent_slug=").push_bind(parent_slug);
        }
        PermissionApplicator::new(self.0, user).restrict_entity_relation_sql(&mut q);
        q.push(" ORDER BY r.id DESC LIMIT 1");
        Ok(q.build_query_scalar().fetch_optional(&self.0.pool).await?)
    }

    pub(crate) async fn record(&self, db: &mut MySqlConnection, entity: &Entity) -> DomainResult<()> {
        if entity.slug.is_empty() {
            return Ok(());
        }
        let history = self.0.prefix.table("slug_history");
        let table = self.0.prefix.table("entities");
        let parent = self.0.book_slug(db, entity.book_id).await?;
        let latest: Option<(String, Option<String>)> = sqlx::query_as(AssertSqlSafe(format!("SELECT slug,parent_slug FROM {history} WHERE sluggable_id=? AND sluggable_type=? ORDER BY id DESC LIMIT 1")))
            .bind(entity.key.id).bind(entity.key.kind.as_str()).fetch_optional(&mut *db).await?;
        if latest == Some((entity.slug.clone(), parent.clone())) {
            return Ok(());
        }
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {history} (sluggable_type,sluggable_id,slug,parent_slug,created_at,updated_at) VALUES (?,?,?,?,NOW(),NOW())")))
            .bind(entity.key.kind.as_str()).bind(entity.key.id).bind(&entity.slug).bind(parent).execute(&mut *db).await?;
        if entity.key.kind == EntityType::Book {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {history} (sluggable_type,sluggable_id,slug,parent_slug,created_at,updated_at) SELECT type,id,slug,?,NOW(),NOW() FROM {table} WHERE book_id=? AND type IN (?,?)")))
                .bind(&entity.slug).bind(entity.key.id).bind("page").bind("chapter").execute(db).await?;
        }
        Ok(())
    }
}

impl Repository {
    /// Overrides default content handling for this repository.
    pub fn with_content_options(mut self, options: ContentOptions) -> Self {
        self.content = options;
        self
    }

    pub(crate) async fn book_slug(
        &self,
        db: &mut MySqlConnection,
        book: Option<u64>,
    ) -> sqlx::Result<Option<String>> {
        let Some(id) = book else {
            return Ok(None);
        };
        let entities = self.prefix.table("entities");
        sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT slug FROM {entities} WHERE id=? AND type=?"
        )))
        .bind(id)
        .bind("book")
        .fetch_optional(db)
        .await
    }

    /// Looks up a non-deleted, visible entity using its composite key.
    pub async fn visible_entity(&self, actor: &UserContext, key: EntityKey) -> DomainResult<Option<Entity>> {
        self.visible_select(actor, key.kind, Some(key.id), None, None)
            .await
            .map(|mut rows| rows.pop())
    }

    /// Lists non-deleted, visible entities of one type (including own drafts for pages).
    pub async fn list_visible_entities(
        &self,
        actor: &UserContext,
        kind: EntityType,
    ) -> DomainResult<Vec<Entity>> {
        self.visible_select(actor, kind, None, None, None).await
    }

    /// Resolves a canonical slug within the supplied book, if applicable.
    pub async fn visible_by_slug(
        &self,
        actor: &UserContext,
        kind: EntityType,
        slug: &str,
        book_id: Option<u64>,
    ) -> DomainResult<Option<Entity>> {
        if matches!(kind, EntityType::Chapter | EntityType::Page) && book_id.is_none() {
            return Err(DomainError::Invalid("a book ID is required for a child slug"));
        }
        self.visible_select(actor, kind, None, Some(slug), book_id)
            .await
            .map(|rows| rows.into_iter().next())
    }

    async fn visible_select(
        &self,
        actor: &UserContext,
        kind: EntityType,
        id: Option<u64>,
        slug: Option<&str>,
        book: Option<u64>,
    ) -> DomainResult<Vec<Entity>> {
        let entities = self.prefix.table("entities");
        let pages = self.prefix.table("entity_page_data");
        let mut q = QueryBuilder::<MySql>::new(format!("SELECT e.* FROM {entities} e"));
        if kind == EntityType::Page {
            q.push(format!(" JOIN {pages} p ON p.page_id=e.id"));
        }
        q.push(" WHERE e.type=")
            .push_bind(kind.as_str())
            .push(" AND e.deleted_at IS NULL");
        if let Some(id) = id {
            q.push(" AND e.id=").push_bind(id);
        }
        if let Some(slug) = slug {
            q.push(" AND e.slug=").push_bind(slug);
        }
        if let Some(book) = book {
            q.push(" AND e.book_id=").push_bind(book);
        }
        let access = PermissionApplicator::new(self, actor);
        access.restrict_entity_sql(&mut q);
        if kind == EntityType::Page {
            access.restrict_drafts_sql(&mut q);
        }
        q.push(" ORDER BY e.priority, e.id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Loads a visible shelf with its description and metadata.
    pub async fn visible_shelf(&self, actor: &UserContext, id: u64) -> DomainResult<Option<Shelf>> {
        self.visible_container(actor, EntityKey::new(id, EntityType::Shelf))
            .await
    }

    /// Loads a visible book with its description and metadata.
    pub async fn visible_book(&self, actor: &UserContext, id: u64) -> DomainResult<Option<Book>> {
        self.visible_container(actor, EntityKey::new(id, EntityType::Book))
            .await
    }

    /// Loads a visible chapter with its description and metadata.
    pub async fn visible_chapter(&self, actor: &UserContext, id: u64) -> DomainResult<Option<Chapter>> {
        self.visible_container(actor, EntityKey::new(id, EntityType::Chapter))
            .await
    }

    async fn visible_container<T: for<'r> FromRow<'r, MySqlRow> + Unpin + Send>(
        &self,
        actor: &UserContext,
        key: EntityKey,
    ) -> DomainResult<Option<T>> {
        let e = self.prefix.table("entities");
        let c = self.prefix.table("entity_container_data");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT e.*,c.* FROM {e} e JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type WHERE e.id="
        ));
        q.push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str())
            .push(" AND e.deleted_at IS NULL");
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut q);
        Ok(q.build_query_as().fetch_optional(&self.pool).await?)
    }

    /// Loads a non-deleted, visible page and its content.
    pub async fn visible_page(&self, actor: &UserContext, id: u64) -> DomainResult<Option<Page>> {
        Ok(self.page_link_query(actor, id).await?.map(|link| link.page))
    }

    /// Resolves `/link/{id}` without exposing deleted pages or other users' drafts.
    pub async fn resolve_link(&self, actor: &UserContext, id: u64) -> DomainResult<Option<PageLink>> {
        self.page_link_query(actor, id).await
    }

    async fn page_link_query(&self, actor: &UserContext, id: u64) -> DomainResult<Option<PageLink>> {
        #[derive(sqlx::FromRow)]
        struct LinkRow {
            #[sqlx(flatten)]
            page: Page,
            book_slug: String,
        }
        let e = self.prefix.table("entities");
        let p = self.prefix.table("entity_page_data");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT e.*,p.*,b.slug AS book_slug FROM {e} e JOIN {p} p ON p.page_id=e.id JOIN {e} b ON b.id=e.book_id AND b.type="
        ));
        q.push_bind("book")
            .push(" AND b.deleted_at IS NULL WHERE e.id=")
            .push_bind(id)
            .push(" AND e.type=")
            .push_bind("page")
            .push(" AND e.deleted_at IS NULL");
        let access = PermissionApplicator::new(self, actor);
        access.restrict_entity_sql(&mut q);
        access.restrict_drafts_sql(&mut q);
        Ok(q.build_query_as::<LinkRow>()
            .fetch_optional(&self.pool)
            .await?
            .map(|row| PageLink {
                page: row.page,
                book_slug: row.book_slug,
            }))
    }

    /// Creates a shelf owned by the actor.
    pub async fn create_shelf(&self, actor: &UserContext, input: &ContainerInput<'_>) -> DomainResult<Shelf> {
        let id = self
            .create_container(actor, EntityType::Shelf, None, input)
            .await?;
        self.shelf(id).await?.ok_or(DomainError::NotFound)
    }

    /// Creates a book owned by the actor.
    pub async fn create_book(&self, actor: &UserContext, input: &ContainerInput<'_>) -> DomainResult<Book> {
        let id = self
            .create_container(actor, EntityType::Book, None, input)
            .await?;
        self.book(id).await?.ok_or(DomainError::NotFound)
    }

    /// Creates a chapter within a book.
    pub async fn create_chapter(
        &self,
        actor: &UserContext,
        book: u64,
        input: &ContainerInput<'_>,
    ) -> DomainResult<Chapter> {
        let id = self
            .create_container(actor, EntityType::Chapter, Some(book), input)
            .await?;
        self.chapter(id).await?.ok_or(DomainError::NotFound)
    }

    async fn create_container(
        &self,
        actor: &UserContext,
        kind: EntityType,
        book: Option<u64>,
        input: &ContainerInput<'_>,
    ) -> DomainResult<u64> {
        validate_name(input.name)?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let priority = match (kind, book) {
            (EntityType::Shelf, _) => {
                actor.require(Permission::BookshelfCreateAll)?;
                None
            }
            (EntityType::Book, _) => {
                actor.require(Permission::BookCreateAll)?;
                None
            }
            (EntityType::Chapter, Some(id)) => {
                let parent = self
                    .lock_entity(&mut tx, EntityKey::new(id, EntityType::Book))
                    .await?;
                let access = PermissionApplicator::new(self, actor);
                access.require(&mut tx, &parent, Permission::View).await?;
                access
                    .require(&mut tx, &parent, Permission::ChapterCreate)
                    .await?;
                Some(self.next_priority(&mut tx, id, None).await?)
            }
            _ => return Err(DomainError::Invalid("invalid container parent")),
        };
        let slug = SlugGenerator(self)
            .entity_slug(&mut tx, kind, book, input.name, None)
            .await?;
        let table = self.prefix.table("entities");
        let id = sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (type,name,slug,book_id,priority,created_by,updated_by,owned_by,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,NOW(),NOW())")))
            .bind(kind.as_str()).bind(input.name.trim()).bind(slug).bind(book).bind(priority)
            .bind(actor.id()).bind(actor.id()).bind(actor.id()).execute(&mut *tx).await?.last_insert_id();
        let key = EntityKey::new(id, kind);
        self.store_container(&mut tx, actor, key, input).await?;
        JointPermissionBuilder(self)
            .rebuild(&mut tx, Some(key), None)
            .await?;
        self.record_activity(&mut tx, actor.id(), event(kind, true), key, "")
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Replaces editable shelf, book or chapter fields and records previous URLs on rename.
    pub async fn update_container(
        &self,
        actor: &UserContext,
        key: EntityKey,
        input: &ContainerInput<'_>,
    ) -> DomainResult<Entity> {
        if key.kind == EntityType::Page {
            return Err(DomainError::Invalid("expected a container"));
        }
        validate_name(input.name)?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let mut row = self.lock_entity(&mut tx, key).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &row, Permission::View).await?;
        access.require(&mut tx, &row, Permission::Update).await?;
        self.rename(&mut tx, &mut row, input.name).await?;
        self.store_container(&mut tx, actor, key, input).await?;
        let table = self.prefix.table("entities");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,slug=?,updated_by=?,updated_at=NOW() WHERE id=? AND type=?"
        )))
        .bind(&row.name)
        .bind(&row.slug)
        .bind(actor.id())
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *tx)
        .await?;
        self.record_activity(&mut tx, actor.id(), event(key.kind, false), key, "")
            .await?;
        let row = self.lock_entity(&mut tx, key).await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn store_container(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        key: EntityKey,
        input: &ContainerInput<'_>,
    ) -> DomainResult<()> {
        let data = self.prefix.table("entity_container_data");
        let (text, html) = self.content.prepare(input.description_html)?;
        if let Some(template) = input.default_template_id {
            let entities = self.prefix.table("entities");
            let pages = self.prefix.table("entity_page_data");
            let mut query = QueryBuilder::<MySql>::new(format!(
                "SELECT e.id FROM {entities} e JOIN {pages} p ON p.page_id=e.id WHERE e.id="
            ));
            query
                .push_bind(template)
                .push(" AND e.type=")
                .push_bind("page")
                .push(" AND e.deleted_at IS NULL AND p.draft=")
                .push_bind(false)
                .push(" AND p.template=")
                .push_bind(true);
            PermissionApplicator::new(self, actor).restrict_entity_sql(&mut query);
            if query
                .build_query_scalar::<u64>()
                .fetch_optional(&mut *db)
                .await?
                .is_none()
            {
                return Err(DomainError::Invalid(
                    "default template must be a published template",
                ));
            }
        }
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {data} (entity_id,entity_type,description,description_html,default_template_id,image_id,sort_rule_id) VALUES (?,?,?,?,?,?,?) ON DUPLICATE KEY UPDATE description=VALUES(description),description_html=VALUES(description_html),default_template_id=VALUES(default_template_id),image_id=VALUES(image_id),sort_rule_id=VALUES(sort_rule_id)")))
            .bind(key.id).bind(key.kind.as_str()).bind(text).bind(html).bind(input.default_template_id).bind(input.image_id).bind(input.sort_rule_id)
            .execute(db).await?;
        Ok(())
    }

    pub(crate) async fn rename(
        &self,
        db: &mut MySqlConnection,
        entity: &mut Entity,
        name: &str,
    ) -> DomainResult<()> {
        validate_name(name)?;
        if entity.name != name.trim() || entity.slug.is_empty() {
            let slug = SlugGenerator(self)
                .entity_slug(db, entity.key.kind, entity.book_id, name, Some(entity.key.id))
                .await?;
            if slug != entity.slug {
                SlugHistory(self).record(db, entity).await?;
            }
            entity.slug = slug;
        }
        entity.name = name.trim().into();
        Ok(())
    }

    /// Reparents a page or chapter, updating history and grants for affected descendants.
    pub async fn move_entity(
        &self,
        actor: &UserContext,
        key: EntityKey,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<Entity> {
        if !matches!(key.kind, EntityType::Page | EntityType::Chapter)
            || (key.kind == EntityType::Chapter && chapter.is_some())
        {
            return Err(DomainError::Invalid("invalid move"));
        }
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let source = self.lock_entity(&mut tx, key).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &source, Permission::View).await?;
        access.require(&mut tx, &source, Permission::Update).await?;
        access.require(&mut tx, &source, Permission::Delete).await?;
        if key.kind == EntityType::Page {
            self.require_draft_owner(&mut tx, actor, &source).await?;
        }
        let parent = self.lock_parent(&mut tx, book, chapter).await?;
        access.require(&mut tx, &parent, Permission::View).await?;
        access
            .require(
                &mut tx,
                &parent,
                if key.kind == EntityType::Page {
                    Permission::PageCreate
                } else {
                    Permission::ChapterCreate
                },
            )
            .await?;
        if (source.book_id, source.chapter_id.filter(|id| *id != 0)) == (Some(book), chapter) {
            return Ok(source);
        }
        let priority = self.next_priority(&mut tx, book, chapter).await?;
        self.move_row(&mut tx, actor, &source, book, chapter, Some(priority))
            .await?;
        if key.kind == EntityType::Chapter && source.book_id != Some(book) {
            let table = self.prefix.table("entities");
            let children: Vec<Entity> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE type=? AND chapter_id=? ORDER BY id FOR UPDATE"
            )))
            .bind("page")
            .bind(key.id)
            .fetch_all(&mut *tx)
            .await?;
            for page in children {
                self.move_row(&mut tx, actor, &page, book, Some(key.id), page.priority)
                    .await?;
            }
        }
        JointPermissionBuilder(self)
            .rebuild(&mut tx, Some(key), None)
            .await?;
        self.record_activity(
            &mut tx,
            actor.id(),
            if key.kind == EntityType::Page {
                "page_move"
            } else {
                "chapter_move"
            },
            key,
            "",
        )
        .await?;
        let out = self.lock_entity(&mut tx, key).await?;
        tx.commit().await?;
        Ok(out)
    }

    async fn move_row(
        &self,
        db: &mut MySqlConnection,
        actor: &UserContext,
        row: &Entity,
        book: u64,
        chapter: Option<u64>,
        priority: Option<u32>,
    ) -> DomainResult<()> {
        let table = self.prefix.table("entities");
        let slug = if row.book_id == Some(book) || row.slug.is_empty() {
            row.slug.clone()
        } else {
            SlugHistory(self).record(db, row).await?;
            SlugGenerator(self)
                .entity_slug(db, row.key.kind, Some(book), &row.name, Some(row.key.id))
                .await?
        };
        sqlx::query(AssertSqlSafe(format!("UPDATE {table} SET book_id=?,chapter_id=?,slug=?,priority=?,updated_by=?,updated_at=NOW() WHERE id=? AND type=?")))
            .bind(book).bind(chapter).bind(slug).bind(priority).bind(actor.id()).bind(row.key.id).bind(row.key.kind.as_str()).execute(db).await?;
        Ok(())
    }

    pub(crate) async fn lock_parent(
        &self,
        db: &mut MySqlConnection,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<Entity> {
        let parent = self
            .lock_entity(db, EntityKey::new(book, EntityType::Book))
            .await?;
        if let Some(chapter) = chapter {
            let chapter = self
                .lock_entity(db, EntityKey::new(chapter, EntityType::Chapter))
                .await?;
            if chapter.book_id != Some(book) {
                return Err(DomainError::Invalid("chapter is not in the supplied book"));
            }
            Ok(chapter)
        } else {
            Ok(parent)
        }
    }

    pub(crate) async fn next_priority(
        &self,
        db: &mut MySqlConnection,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<u32> {
        let e = self.prefix.table("entities");
        let p = self.prefix.table("entity_page_data");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT MAX(e.priority) FROM {e} e LEFT JOIN {p} p ON p.page_id=e.id AND e.type="
        ));
        q.push_bind("page")
            .push(" WHERE e.book_id=")
            .push_bind(book)
            .push(" AND e.deleted_at IS NULL");
        if let Some(chapter) = chapter {
            q.push(" AND e.type=")
                .push_bind("page")
                .push(" AND e.chapter_id=")
                .push_bind(chapter)
                .push(" AND p.draft=")
                .push_bind(false);
        } else {
            q.push(" AND (e.type=")
                .push_bind("chapter")
                .push(" OR (e.type=")
                .push_bind("page")
                .push(" AND (e.chapter_id IS NULL OR e.chapter_id=")
                .push_bind(0u64)
                .push(") AND p.draft=")
                .push_bind(false)
                .push("))");
        }
        let max: Option<u32> = q.build_query_scalar().fetch_one(db).await?;
        Ok(if chapter.is_some() {
            max.map_or(0, |p| p.saturating_add(1))
        } else {
            max.unwrap_or(1).max(1).saturating_add(1)
        })
    }

    /// Replaces ordered membership of a shelf, preserving books hidden from the actor.
    pub async fn sync_shelf_books(&self, actor: &UserContext, shelf: u64, books: &[u64]) -> DomainResult<()> {
        self.edit_memberships(actor, shelf, books, false).await
    }

    /// Attaches one visible book to the end of the shelf, if not already present.
    pub async fn attach_shelf_book(&self, actor: &UserContext, shelf: u64, book: u64) -> DomainResult<()> {
        self.edit_memberships(actor, shelf, &[book], true).await
    }

    async fn edit_memberships(
        &self,
        actor: &UserContext,
        shelf: u64,
        books: &[u64],
        append: bool,
    ) -> DomainResult<()> {
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let row = self
            .lock_entity(&mut tx, EntityKey::new(shelf, EntityType::Shelf))
            .await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &row, Permission::View).await?;
        access.require(&mut tx, &row, Permission::Update).await?;
        let membership = self.prefix.table("bookshelves_books");
        let entities = self.prefix.table("entities");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT e.id FROM {membership} m JOIN {entities} e ON e.id=m.book_id WHERE e.type="
        ));
        q.push_bind("book")
            .push(" AND m.bookshelf_id=")
            .push_bind(shelf)
            .push(" AND e.deleted_at IS NULL");
        access.restrict_entity_sql(&mut q);
        let visible: Vec<u64> = q.build_query_scalar().fetch_all(&mut *tx).await?;
        if !append {
            for id in visible {
                sqlx::query(AssertSqlSafe(format!(
                    "DELETE FROM {membership} WHERE bookshelf_id=? AND book_id=?"
                )))
                .bind(shelf)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
        }
        let max: Option<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT MAX(`order`) FROM {membership} WHERE bookshelf_id=?"
        )))
        .bind(shelf)
        .fetch_one(&mut *tx)
        .await?;
        let mut order = max.map_or(0, |n| n.saturating_add(1));
        let mut seen = HashSet::new();
        for &id in books.iter().filter(|id| seen.insert(**id)) {
            let book = self
                .lock_entity(&mut tx, EntityKey::new(id, EntityType::Book))
                .await?;
            access.require(&mut tx, &book, Permission::View).await?;
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {membership} (bookshelf_id,book_id,`order`) VALUES (?,?,?) ON DUPLICATE KEY UPDATE book_id=VALUES(book_id)")))
                .bind(shelf).bind(id).bind(order).execute(&mut *tx).await?;
            order = order.saturating_add(1);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Lists the visible books in shelf order.
    pub async fn shelf_books(&self, actor: &UserContext, shelf: u64) -> DomainResult<Vec<Book>> {
        let membership = self.prefix.table("bookshelves_books");
        let e = self.prefix.table("entities");
        let c = self.prefix.table("entity_container_data");
        let mut q = QueryBuilder::<MySql>::new(format!(
            "SELECT e.*,c.* FROM {membership} m JOIN {e} e ON e.id=m.book_id JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type WHERE e.type="
        ));
        q.push_bind("book")
            .push(" AND e.deleted_at IS NULL AND m.bookshelf_id=")
            .push_bind(shelf);
        if self.visible_shelf(actor, shelf).await?.is_none() {
            return Err(DomainError::NotFound);
        }
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut q);
        q.push(" ORDER BY m.`order`,m.book_id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Lists visible chapters and pages, grouping pages under visible chapters.
    pub async fn book_contents(
        &self,
        actor: &UserContext,
        book: u64,
        show_drafts: bool,
    ) -> DomainResult<BookContents> {
        if self.visible_book(actor, book).await?.is_none() {
            return Err(DomainError::NotFound);
        }
        let e = self.prefix.table("entities");
        let c = self.prefix.table("entity_container_data");
        let p = self.prefix.table("entity_page_data");
        let access = PermissionApplicator::new(self, actor);
        let mut ch = QueryBuilder::<MySql>::new(format!(
            "SELECT e.*,c.* FROM {e} e JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type WHERE e.type="
        ));
        ch.push_bind("chapter")
            .push(" AND e.book_id=")
            .push_bind(book)
            .push(" AND e.deleted_at IS NULL");
        access.restrict_entity_sql(&mut ch);
        ch.push(" ORDER BY e.priority,e.id");
        let chapters: Vec<Chapter> = ch.build_query_as().fetch_all(&self.pool).await?;
        let mut items: Vec<_> = chapters
            .into_iter()
            .map(|chapter| {
                BookContent::Chapter(ChapterContents {
                    chapter,
                    pages: Vec::new(),
                })
            })
            .collect();
        let lookup: HashMap<u64, usize> = items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| match item {
                BookContent::Chapter(ch) => Some((ch.chapter.entity.key.id, i)),
                _ => None,
            })
            .collect();

        let mut pages = QueryBuilder::<MySql>::new(format!(
            "SELECT e.*,p.* FROM {e} e JOIN {p} p ON p.page_id=e.id WHERE e.type="
        ));
        pages
            .push_bind("page")
            .push(" AND e.book_id=")
            .push_bind(book)
            .push(" AND e.deleted_at IS NULL");
        access.restrict_entity_sql(&mut pages);
        if show_drafts {
            access.restrict_drafts_sql(&mut pages);
        } else {
            pages.push(" AND p.draft=").push_bind(false);
        }
        pages.push(" ORDER BY p.draft DESC,e.priority,e.id");
        let pages: Vec<Page> = pages.build_query_as().fetch_all(&self.pool).await?;
        for page in pages {
            if let Some(BookContent::Chapter(ch)) = page
                .entity
                .chapter_id
                .and_then(|id| lookup.get(&id))
                .and_then(|i| items.get_mut(*i))
            {
                ch.pages.push(page);
            } else {
                items.push(BookContent::Page(page));
            }
        }
        items.sort_by_key(|item| match item {
            BookContent::Chapter(ch) => (true, ch.chapter.entity.priority.unwrap_or(0)),
            BookContent::Page(page) => (!page.draft, page.entity.priority.unwrap_or(0)),
        });
        Ok(BookContents { items })
    }
}

pub(crate) fn validate_name(name: &str) -> DomainResult<()> {
    if name.trim().is_empty() || name.trim().chars().count() > 191 {
        return Err(DomainError::Invalid("name must have 1–191 characters"));
    }
    Ok(())
}

fn event(kind: EntityType, create: bool) -> &'static str {
    match (kind, create) {
        (EntityType::Shelf, true) => "bookshelf_create",
        (EntityType::Shelf, false) => "bookshelf_update",
        (EntityType::Book, true) => "book_create",
        (EntityType::Book, false) => "book_update",
        (EntityType::Chapter, true) => "chapter_create",
        (EntityType::Chapter, false) => "chapter_update",
        (EntityType::Page, true) => "page_create",
        (EntityType::Page, false) => "page_update",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slugs_and_fallback() {
        assert_eq!(SlugGenerator::slugify("À propos @ Work"), "a-propos-at-work");
        assert_eq!(SlugGenerator::slugify("Foo_bar--baz"), "foo-bar-baz");
        let fallback = SlugGenerator::slugify("???");
        assert_eq!(fallback.len(), 5);
        assert!(fallback.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn purifier_and_text() -> DomainResult<()> {
        let (text, html) = ContentOptions::default()
            .prepare("<p onclick='x()'>Hello &amp; goodbye</p><script>attack()</script>")?;
        assert_eq!(text, "Hello & goodbye");
        assert!(!html.contains("onclick"));
        assert!(!html.contains("attack"));
        let (_, html) = ContentOptions::default().prepare("<h2 id='outline'>Outline</h2><table><tr><td>Cell</td></tr></table><a href='javascript:x()'>bad</a>")?;
        assert!(html.contains("<h2 id=\"outline\">Outline</h2>"));
        assert!(html.contains("<td>Cell</td>"));
        assert!(!html.contains("javascript:"));
        Ok(())
    }
}
