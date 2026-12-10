use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use crate::db::QueryBuilder;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dom_query::Document;
use serde_json::{Value, json};
use url::Url;

use super::php_truthy;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::OxShelfConfig,
    entities::{BookContent, BookContents, ChapterContents},
    markdown::html_to_markdown,
    media::{ImageService, MediaStorage},
    models::{Book, Entity, EntityKey, EntityType, Page},
    permissions::Permission,
    references::PageIncludeParser,
    repository::Repository,
};

/// An export representation, selected by its BookStack route suffix.
///
/// ```
/// use oxshelf_core::exports::ExportFormat;
/// assert_eq!(ExportFormat::from_path("plaintext").map(ExportFormat::extension), Some("txt"));
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// Self-contained HTML.
    Html,
    /// Printable PDF.
    Pdf,
    /// Markdown source.
    Markdown,
    /// Human-readable text.
    Plaintext,
    /// Portable BookStack ZIP.
    Zip,
}

impl ExportFormat {
    /// Matches a route suffix such as `markdown`.
    pub fn from_path(name: &str) -> Option<Self> {
        Some(match name {
            "html" => Self::Html,
            "pdf" => Self::Pdf,
            "markdown" => Self::Markdown,
            "plaintext" => Self::Plaintext,
            "zip" => Self::Zip,
            _ => return None,
        })
    }

    /// Returns the filename extension, e.g. `md`.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Pdf => "pdf",
            Self::Markdown => "md",
            Self::Plaintext => "txt",
            Self::Zip => "zip",
        }
    }

    /// BookStack serves all five export representations as forced downloads.
    pub fn content_type(self) -> &'static str {
        "application/octet-stream"
    }
}

/// A permission-filtered snapshot for the format supplied to [ExportFormatter::load].
///
/// ```
/// # fn slug(doc: &oxshelf_core::exports::ExportDocument) -> &str {
/// doc.slug()
/// # }
/// ```
pub struct ExportDocument {
    pub(super) root: ExportRoot,
    pub(super) format: ExportFormat,
}

pub(super) enum ExportRoot {
    Book(Book, BookContents),
    Chapter(ChapterContents),
    Page(Page),
}

impl ExportDocument {
    /// The canonical entity slug for the download filename.
    pub fn slug(&self) -> &str {
        &match &self.root {
            ExportRoot::Book(book, _) => &book.entity,
            ExportRoot::Chapter(chapter) => &chapter.chapter.entity,
            ExportRoot::Page(page) => &page.entity,
        }
        .slug
    }
}

/// Formats export snapshots using the requesting actor's visibility and storage permissions.
///
/// ```
/// # fn example<'a>(repo: &'a oxshelf_core::repository::Repository, actor: &'a oxshelf_core::auth::UserContext, disks: &'a oxshelf_core::media::MediaStorage, config: &'a oxshelf_core::config::OxShelfConfig) {
/// let formatter = oxshelf_core::exports::ExportFormatter::new(repo, actor, disks, config);
/// # }
/// ```
pub struct ExportFormatter<'a> {
    pub(super) repo: &'a Repository,
    pub(super) actor: &'a UserContext,
    pub(super) disks: &'a MediaStorage,
    pub(super) config: &'a OxShelfConfig,
}

impl<'a> ExportFormatter<'a> {
    /// Binds an exporter to a single requesting actor.
    pub fn new(
        repo: &'a Repository,
        actor: &'a UserContext,
        disks: &'a MediaStorage,
        config: &'a OxShelfConfig,
    ) -> Self {
        Self {
            repo,
            actor,
            disks,
            config,
        }
    }

    /// Resolves an export route's canonical slugs, applying View to its target.
    /// The book and any ancestor pages must also be visible.
    ///
    /// ```no_run
    /// # async fn example(formatter: &oxshelf_core::exports::ExportFormatter<'_>) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::models::EntityType;
    /// let page = formatter.key_for_slugs("manual", Some((EntityType::Page, "start"))).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn key_for_slugs(
        &self,
        book: &str,
        child: Option<(EntityType, &str)>,
    ) -> DomainResult<EntityKey> {
        self.actor.require(Permission::ContentExport)?;
        let mut query = QueryBuilder::new("SELECT e.id,e.type");
        self.repo.graph_from(&mut query, self.actor, true);
        let (kind, slug) = match child {
            Some((kind @ (EntityType::Page | EntityType::Chapter), slug)) => {
                query.push(" AND ");
                self.repo.kind().slug_matches(&mut query, "b.slug", book);
                (kind, slug)
            }
            None => (EntityType::Book, book),
            _ => return Err(DomainError::NotFound),
        };
        query.push(" AND e.type=").push_bind(kind.as_str()).push(" AND ");
        self.repo.kind().slug_matches(&mut query, "e.slug", slug);
        query
            .push(" ORDER BY e.priority")
            .push(self.repo.kind().asc())
            .push(",e.id LIMIT 1");
        query
            .build_query_as()
            .fetch_optional(&self.repo.pool)
            .await?
            .ok_or(DomainError::NotFound)
    }

    /// Loads the root and children visible to this actor using the format's draft rules.
    ///
    /// ```no_run
    /// # async fn example(formatter: &oxshelf_core::exports::ExportFormatter<'_>, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::exports::ExportFormat;
    /// let export = formatter.load(key, ExportFormat::Markdown).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn load(&self, key: EntityKey, format: ExportFormat) -> DomainResult<ExportDocument> {
        if !self.actor.has(Permission::ContentExport) {
            return Err(DomainError::Forbidden);
        }
        let root = match key.kind {
            EntityType::Page => ExportRoot::Page(
                self.repo
                    .graph_export_page(self.actor, key.id)
                    .await?
                    .ok_or(DomainError::NotFound)?,
            ),
            EntityType::Chapter => {
                let entities = self.repo.table("entities");
                let containers = self.repo.table("entity_container_data");
                let mut query = QueryBuilder::new(format!(
                    "SELECT e.*,c.* FROM {entities} e
                     JOIN {containers} c ON c.entity_id=e.id AND c.entity_type='chapter'
                     JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
                     WHERE e.type='chapter' AND e.deleted_at IS NULL AND e.id="
                ));
                query.push_bind(key.id);
                crate::permissions::PermissionApplicator::new(self.repo, self.actor)
                    .restrict_navigation_sql(&mut query);
                let chapter = query
                    .build_query_as()
                    .fetch_optional(&self.repo.pool)
                    .await?
                    .ok_or(DomainError::NotFound)?;
                let pages = self.chapter_pages(key.id, format != ExportFormat::Zip).await?;
                ExportRoot::Chapter(ChapterContents { chapter, pages })
            }
            EntityType::Book => {
                let book = self
                    .repo
                    .visible_book(self.actor, key.id)
                    .await?
                    .ok_or(DomainError::NotFound)?;
                let mut tree = self.repo.book_contents(self.actor, key.id, false).await?;
                match format {
                    ExportFormat::Zip => tree.items.retain(|item| {
                        !matches!(item, BookContent::Page(page) if page.entity.chapter_id.is_some_and(|id| id != 0))
                    }),
                    ExportFormat::Markdown | ExportFormat::Plaintext => {
                        for item in &mut tree.items {
                            if let BookContent::Chapter(chapter) = item {
                                chapter.pages = self.chapter_pages(chapter.chapter.entity.key.id, true).await?;
                            }
                        }
                    }
                    ExportFormat::Html | ExportFormat::Pdf => {}
                }
                ExportRoot::Book(book, tree)
            }
            _ => return Err(DomainError::NotFound),
        };
        Ok(ExportDocument { root, format })
    }

    async fn chapter_pages(&self, chapter: u64, drafts: bool) -> DomainResult<Vec<Page>> {
        let mut query = QueryBuilder::new("SELECT e.*,p.*");
        self.repo.graph_from(&mut query, self.actor, drafts);
        query
            .push(" AND e.type='page' AND e.chapter_id=")
            .push_bind(chapter);
        query
            .push(" ORDER BY p.draft DESC,e.priority")
            .push(self.repo.kind().asc())
            .push(",e.id ASC");
        Ok(query.build_query_as().fetch_all(&self.repo.pool).await?)
    }

    /// Generates the chosen Markdown or plaintext representation.
    pub async fn text(&self, doc: &ExportDocument) -> DomainResult<String> {
        let markdown = match doc.format {
            ExportFormat::Markdown => true,
            ExportFormat::Plaintext => false,
            _ => return Err(DomainError::Invalid("not a text export")),
        };
        match &doc.root {
            ExportRoot::Page(page) => self.page_text(page, markdown, false).await,
            ExportRoot::Chapter(ch) => self.chapter_text(ch, markdown).await,
            ExportRoot::Book(book, tree) => {
                let mut children = Vec::new();
                for item in &tree.items {
                    children.push(match item {
                        BookContent::Chapter(ch) => self.chapter_text(ch, markdown).await?,
                        BookContent::Page(page) => self.page_text(page, markdown, true).await?,
                    });
                }
                container_text(&book.entity.name, &book.data, markdown, true, &children)
            }
        }
    }

    async fn chapter_text(&self, ch: &ChapterContents, markdown: bool) -> DomainResult<String> {
        let mut children = Vec::new();
        for page in &ch.pages {
            children.push(self.page_text(page, markdown, true).await?);
        }
        container_text(
            &ch.chapter.entity.name,
            &ch.chapter.data,
            markdown,
            false,
            &children,
        )
    }

    async fn page_text(&self, page: &Page, markdown: bool, from_parent: bool) -> DomainResult<String> {
        if markdown {
            return page_markdown(&page.entity.name, &page.markdown, &page.html);
        }
        let html = PageIncludeParser::new(self.repo, self.actor).render(page).await?;
        Ok(page_plaintext(&page.entity.name, &html, from_parent))
    }

    /// Prepares the corresponding Blade view and data, expanding page includes.
    pub async fn view(&self, doc: &ExportDocument) -> DomainResult<(&'static str, Value)> {
        Ok(match &doc.root {
            ExportRoot::Page(page) => ("exports.page", json!({"page":self.page_view(page, true).await?})),
            ExportRoot::Chapter(ch) => {
                let chapter = self.chapter_view(ch).await?;
                ("exports.chapter", json!({"chapter":chapter}))
            }
            ExportRoot::Book(book, tree) => {
                let mut children = Vec::new();
                for item in &tree.items {
                    children.push(match item {
                        BookContent::Chapter(ch) => self.chapter_view(ch).await?,
                        BookContent::Page(page) => self.page_view(page, false).await?,
                    });
                }
                (
                    "exports.book",
                    json!({
                        "book": container_view(&book.entity, &description_html(&book.data)?),
                        "children": children
                    }),
                )
            }
        })
    }

    async fn chapter_view(&self, ch: &ChapterContents) -> DomainResult<Value> {
        let mut data = container_view(&ch.chapter.entity, &description_html(&ch.chapter.data)?);
        let mut pages = Vec::new();
        for page in &ch.pages {
            pages.push(self.page_view(page, false).await?);
        }
        data["pages"] = json!(pages);
        Ok(data)
    }

    async fn page_view(&self, page: &Page, with_meta: bool) -> DomainResult<Value> {
        let html = PageIncludeParser::new(self.repo, self.actor).render(page).await?;
        let mut view = json!({
            "kind": "page",
            "id": page.entity.key.id,
            "name": page.entity.name,
            "rendered_html": html,
        });
        if with_meta {
            view["revision_count"] = json!(page.revision_count);
            view["created"] = json!(self.format_date(page.entity.created_at));
            view["updated"] = json!(self.format_date(page.entity.updated_at));
            view["created_by"] = json!(self.author_name(page.entity.created_by).await?);
            view["updated_by"] = json!(self.author_name(page.entity.updated_by).await?);
        }
        Ok(view)
    }

    fn format_date(&self, date: Option<time::OffsetDateTime>) -> String {
        date.and_then(|date| jiff::Timestamp::new(date.unix_timestamp(), date.nanosecond() as i32).ok())
            .map(|timestamp| {
                timestamp
                    .to_zoned_datetime(self.config.display_timezone().clone())
                    .strftime("%Y-%m-%d %H:%M:%S %Z")
                    .to_string()
            })
            .unwrap_or_default()
    }

    async fn author_name(&self, user: Option<u32>) -> DomainResult<Option<String>> {
        let Some(id) = user else { return Ok(None) };
        Ok(self.repo.user(id).await?.map(|user| user.name))
    }

    pub(super) async fn image_asset(
        &self,
        images: &ImageService<'_>,
        url: &Url,
        cap: u64,
    ) -> DomainResult<(&'static str, Vec<u8>)> {
        let path = self.disks.image_url_path(url)?;
        if path.to_ascii_lowercase().ends_with(".svg") {
            let object = images.open_authorized(Some(self.actor), &path).await?;
            let bytes = object_bytes(object, cap.min(1024 * 1024)).await?;
            let safe = super::svg::sanitize(&bytes).ok_or(DomainError::NotFound)?;
            if safe.len() as u64 > cap {
                return Err(DomainError::NotFound);
            }
            return Ok(("image/svg+xml", safe));
        }
        let image = images.api_image_for_url(self.actor, url).await?;
        Ok((image.mime, object_bytes(image.object, cap).await?))
    }

    /// Embeds accessible uploads without fetching arbitrary remote URLs, then expands relative links.
    /// Missing or unauthorized images retain their original URL.
    pub async fn contain_html(&self, html: &str) -> String {
        let base = app_base(self.config);
        let mut seen = HashSet::new();
        let urls: Vec<_> = Document::from(html)
            .select("img[src]")
            .nodes()
            .iter()
            .filter_map(|node| node.attr("src").map(|v| v.to_string()))
            .filter(|raw| {
                base.as_ref()
                    .and_then(|b| app_link(b, raw))
                    .is_some_and(|url| self.disks.image_url_path(&url).is_ok())
                    && seen.insert(raw.clone())
            })
            .take(128)
            .collect();
        let images = ImageService::new(self.repo, self.disks);
        let mut embedded = HashMap::new();
        let max_bytes = 8 * 1024 * 1024;
        let mut budget = max_bytes;
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            for raw in urls {
                if budget == 0 {
                    break;
                }
                let Some(url) = base.as_ref().and_then(|base| app_link(base, &raw)) else {
                    continue;
                };
                let Some(image) = tokio::time::timeout(Duration::from_secs(3), async {
                    let (mime, bytes) = self.image_asset(&images, &url, budget as u64).await.ok()?;
                    Some(data_uri(mime, &bytes))
                })
                .await
                .ok()
                .flatten() else {
                    continue;
                };
                if image.len() <= budget {
                    budget -= image.len();
                    embedded.insert(raw, image);
                }
            }
        })
        .await;
        let document = Document::from(html);
        let mut remaining = max_bytes;
        for node in document.select("img[src]").nodes() {
            if let Some(value) = node.attr("src").and_then(|src| embedded.get(src.as_ref()))
                && value.len() <= remaining
            {
                remaining -= value.len();
                node.set_attr("src", value);
                node.remove_attr("srcset");
            }
        }
        for node in document.select("a[href]").nodes() {
            let Some(href) = node.attr("href") else { continue };
            if !href.starts_with('#')
                && Url::parse(&href).is_err()
                && let Some(url) = base.as_ref().and_then(|base| app_link(base, &href))
            {
                node.set_attr("href", url.as_str());
            }
        }
        document.html().to_string()
    }
}

pub(super) fn app_base(config: &OxShelfConfig) -> Option<Url> {
    let url = config.url(&[]).ok()?;
    Url::parse(&format!("{}/", url.as_str().trim_end_matches('/'))).ok()
}

pub(super) fn app_link(base: &Url, reference: &str) -> Option<Url> {
    let reference = reference.trim();
    if reference.starts_with('/')
        && !reference.starts_with("//")
        && !reference.starts_with(base.path())
        && reference != base.path().trim_end_matches('/')
    {
        base.join(reference.trim_start_matches('/')).ok()
    } else {
        base.join(reference).ok()
    }
}

pub(super) fn data_uri(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

pub(super) async fn object_bytes(object: crate::media::StoredObject, cap: u64) -> DomainResult<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let size = object.metadata().len;
    if size > cap {
        return Err(DomainError::Invalid("export file exceeds its byte limit"));
    }
    let mut bytes = Vec::new();
    object
        .reader(None)
        .await?
        .take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| DomainError::Storage)?;
    if bytes.len() as u64 != size {
        return Err(DomainError::Storage);
    }
    Ok(bytes)
}

const PHP_TRIM: [char; 6] = [' ', '\t', '\n', '\r', '\0', '\x0b'];

pub(super) fn description_html(data: &crate::models::ContainerData) -> DomainResult<String> {
    let source = if php_truthy(&data.description_html) {
        std::borrow::Cow::Borrowed(data.description_html.as_str())
    } else {
        std::borrow::Cow::Owned(format!(
            "<p>{}</p>",
            crate::markdown::escape(&data.description).replace('\n', "<br />\n")
        ))
    };
    if !php_truthy(strip_description_tags(&source).trim_matches(PHP_TRIM)) {
        return Ok("<p></p>".into());
    }
    let (_, clean) = crate::entities::ContentOptions::default().prepare(&source)?;
    Ok(clean)
}

// The PHP presence check strips markup but does not expand character references.
// This is not a sanitizer: descriptions are still purified before rendering.
fn strip_description_tags(mut source: &str) -> String {
    let mut text = String::new();
    while let Some(open) = source.find('<') {
        text.push_str(&source[..open]);
        source = &source[open + 1..];
        if source.as_bytes().first().is_none_or(u8::is_ascii_whitespace) {
            text.push('<');
            continue;
        }
        if let Some(comment) = source.strip_prefix("!--") {
            source = comment.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        let mut quote = None;
        let mut depth = 1usize;
        let end = source.bytes().enumerate().find_map(|(i, byte)| {
            if let Some(active) = quote {
                if active == byte {
                    quote = None;
                }
            } else {
                match byte {
                    b'\'' | b'"' => quote = Some(byte),
                    b'<' => depth += 1,
                    b'>' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i);
                        }
                    }
                    _ => {}
                }
            }
            None
        });
        source = end.map_or("", |i| &source[i + 1..]);
    }
    text.push_str(source);
    text
}

fn container_view(entity: &Entity, description: &str) -> Value {
    json!({"kind":entity.key.kind.as_str(),"id":entity.key.id,"name":entity.name,"description":description})
}

fn page_markdown(name: &str, markdown: &str, html: &str) -> DomainResult<String> {
    let body = if php_truthy(markdown) {
        markdown.to_owned()
    } else {
        html_to_markdown(html)?
    };
    Ok(format!("# {name}\n\n{body}"))
}

fn page_plaintext(name: &str, html: &str, from_parent: bool) -> String {
    let separator = if from_parent { "\n" } else { "\n\n" };
    format!("{name}{separator}{}", plain(html))
}

fn container_text(
    name: &str,
    data: &crate::models::ContainerData,
    markdown: bool,
    book: bool,
    children: &[String],
) -> DomainResult<String> {
    if !markdown {
        let intro = format!("{name}\n{}", data.description);
        let intro = if book {
            intro.trim_end_matches(PHP_TRIM)
        } else {
            intro.trim_matches(PHP_TRIM)
        };
        return Ok(format!("{intro}\n\n{}", children.join("\n\n")));
    }
    let mut output = format!("# {name}\n\n");
    let description = html_to_markdown(&description_html(data)?)?;
    if php_truthy(&description) {
        output.push_str(&description);
        output.push_str("\n\n");
    }
    output.push_str(&children.join("\n\n"));
    Ok(output.trim_matches(PHP_TRIM).to_owned())
}

fn plain(html: &str) -> String {
    let doc = Document::from(html);
    let Some(body) = doc.select_single("body").nodes().first().cloned() else {
        return String::new();
    };
    let mut text = String::new();
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        if node.is_text() {
            text.push_str(&node.text());
        } else {
            if !node.node_name().as_deref().is_some_and(inline_text_tag) {
                text.push('\n');
            }
            pending.extend(node.children_it(true));
        }
    }
    let mut collapsed = String::new();
    let mut newline = false;
    for ch in text.trim_matches(PHP_TRIM).chars() {
        if ch != '\n' || !newline {
            collapsed.push(ch);
        }
        newline = ch == '\n';
    }
    collapsed
}

fn inline_text_tag(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "b" | "i" | "u" | "strong" | "em" | "small" | "sup" | "sub" | "span" | "div"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ContainerData;

    #[test]
    fn description_emptiness_is_checked_before_entity_decoding() -> DomainResult<()> {
        let mut data = ContainerData {
            description: String::new(),
            description_html: r#"<p title=">">&#48;</p>"#.into(),
            default_template_id: None,
            image_id: None,
            sort_rule_id: None,
        };
        let filtered = description_html(&data)?;
        assert_eq!(Document::fragment(filtered.as_str()).text().as_ref(), "0");
        for empty in [
            "<p>0</p>",
            "<p><br></p>",
            "<p>   </p>",
            "<!-- comment > ignored --><p></p>",
        ] {
            data.description_html = empty.into();
            assert_eq!(description_html(&data)?, "<p></p>");
        }
        Ok(())
    }

    #[test]
    fn legacy_descriptions_are_filtered_and_php_trim_preserves_nbsp() -> DomainResult<()> {
        let mut data = ContainerData {
            description: String::new(),
            description_html: "<p><br>  </p>".into(),
            default_template_id: None,
            image_id: None,
            sort_rule_id: None,
        };
        assert_eq!(description_html(&data)?, "<p></p>");
        data.description_html = "<p onclick=\"bad()\">Hello</p><script>bad()</script>".into();
        assert_eq!(description_html(&data)?, "<p>Hello</p>");
        assert_eq!(plain("<p>&nbsp;content&nbsp;</p>"), "\u{a0}content\u{a0}");
        assert_eq!(
            container_text("Title", &data, true, true, &["last\u{a0} \n".into()])?,
            "# Title\n\nHello\n\nlast\u{a0}"
        );
        Ok(())
    }

    #[test]
    fn markdown_and_plaintext_body_rules() -> DomainResult<()> {
        assert_eq!(page_markdown("Title", "0", "<p>Body</p>")?, "# Title\n\nBody");
        assert_eq!(
            page_markdown("Title", " source\n", "<p>Body</p>")?,
            "# Title\n\n source\n"
        );
        assert_eq!(
            page_plaintext("Title", "<p>One</p><p><b>Two</b></p>", false),
            "Title\n\nOne\nTwo"
        );
        assert_eq!(page_plaintext("Title", "<p>One</p>", true), "Title\nOne");
        let data = ContainerData {
            description: "Description".into(),
            description_html: "<p><strong>Description</strong></p>".into(),
            default_template_id: None,
            image_id: None,
            sort_rule_id: None,
        };
        for book in [false, true] {
            assert_eq!(
                container_text("Title", &data, true, book, &["# Child\n\nBody\n ".into()])?,
                "# Title\n\n**Description**\n\n# Child\n\nBody"
            );
        }
        Ok(())
    }
}
