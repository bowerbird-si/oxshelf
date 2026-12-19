//! Wiki hierarchy, scoped slugs, canonical links and visible entity queries.

use crate::activity::ActivityEvent;
use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    hooks::EntityEvent,
    media::{ImageService, MediaStorage},
    models::{Book, Chapter, Entity, EntityKey, EntityType, Page, Shelf},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    references::ReferenceUpdater,
    repository::Repository,
};
use rand::distr::{Alphanumeric, SampleString};
use sqlx::{AssertSqlSafe, FromRow};
use std::collections::{HashMap, HashSet};

mod wiki_fragment;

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
        db: &mut DbConn,
        kind: EntityType,
        book_id: Option<u64>,
        name: &str,
        except: Option<u64>,
    ) -> DomainResult<String> {
        let table = self.0.table("entities");
        let base = Self::slugify(name);
        let book = if matches!(kind, EntityType::Page | EntityType::Chapter) {
            book_id
        } else {
            None
        };
        let mut slug = candidate(&base, "", 191);
        let null_safe = if db.kind().mysql_family() {
            "<=>"
        } else {
            "IS NOT DISTINCT FROM"
        };
        for _ in 0..64 {
            let exists: bool = crate::db::query_scalar(AssertSqlSafe(format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE type=? AND book_id {null_safe} ? AND LOWER(slug)=LOWER(?) AND deleted_at IS NULL AND (? IS NULL OR id<>?))")))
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
        db: &mut DbConn,
        name: &str,
        except: Option<u32>,
    ) -> DomainResult<String> {
        let table = self.0.table("users");
        let mut slug = candidate(&Self::slugify(name), "", 180);
        for _ in 0..64 {
            let exists: bool = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT 1 FROM {table} WHERE LOWER(slug)=LOWER(?) AND (? IS NULL OR id<>?))"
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

    /// Sanitizes stored page HTML for display, with a visible fallback for refused content.
    ///
    /// ~~~
    /// use oxshelf_core::entities::ContentOptions;
    /// assert_eq!(ContentOptions::prepare_for_read("<p>Notes</p>")?, "<p>Notes</p>");
    /// # Ok::<(), oxshelf_core::DomainError>(())
    /// ~~~
    pub fn prepare_for_read(input: &str) -> DomainResult<String> {
        use laravel_rust_purifier::PurifierError::{ResourceLimit, UnstableFragment};

        let clean = match Self::sanitize_for_read(input) {
            Err(DomainError::Html(ResourceLimit)) => {
                purify_wiki_for_legacy_read(&crate::references::blank_include_tags(input))
            }
            result => result,
        };
        match clean {
            Err(DomainError::Html(ResourceLimit | UnstableFragment)) => {
                Ok("<p>Page content could not be sanitized for display.</p>".into())
            }
            result => result,
        }
    }

    /// Sanitizes HTML for display, returning any sanitizer error to the caller.
    ///
    /// ~~~
    /// use oxshelf_core::entities::ContentOptions;
    /// assert_eq!(ContentOptions::sanitize_for_read("<p>Notes</p>")?, "<p>Notes</p>");
    /// # Ok::<(), oxshelf_core::DomainError>(())
    /// ~~~
    pub fn sanitize_for_read(input: &str) -> DomainResult<String> {
        purify_wiki_with(input, false, &mut purify_wiki_batch).map(|pass| pass.html)
    }

    /// Sanitizes HTML and extracts textual content without interpreting markup as executable code.
    pub fn prepare(self, input: &str) -> DomainResult<(String, String)> {
        let html = if self.filtering {
            purify_wiki(input)?
        } else {
            input.to_owned()
        };
        Ok((plain_text(&html), html))
    }
}

const PURIFIER_BYTES: usize = 1024 * 1024;
const PURIFIER_NODES: usize = 8_192;

pub(crate) fn purify_wiki(input: &str) -> DomainResult<String> {
    checked_wiki_write(purify_wiki_with(input, false, &mut purify_wiki_batch)?)
}

fn checked_wiki_write(pass: WikiPass) -> DomainResult<String> {
    if pass.batched && !matches!(ContentOptions::prepare_for_read(&pass.html), Ok(read) if read == pass.html)
    {
        return Err(laravel_rust_purifier::PurifierError::UnstableFragment.into());
    }
    Ok(pass.html)
}

pub(crate) fn parse_wiki_source(input: &str) -> (dom_query::Document, bool) {
    wiki_fragment::parse(input, false)
}

// Legacy REST reads can contain individual blocks that cannot be sanitized.
// Keep those blocks as inert text and sanitize the rest of the page normally.
fn purify_wiki_for_legacy_read(input: &str) -> DomainResult<String> {
    purify_wiki_with(input, true, &mut purify_wiki_batch).map(|pass| pass.html)
}

struct WikiPass {
    html: String,
    batched: bool,
    tree: Option<wiki_fragment::ExpectedTree>,
}

/// Pages within the purifier's limits use one call. For input html5ever parses
/// without repairs, batching produces the same bytes as a single purifier
/// pass, including IDs.
///
/// For over-limit input html5ever repairs, every piece on the strict path is
/// complete purifier output in the same chain of parent elements, whose start
/// tags come from the purifier. The first retained occurrence of each ID wins
/// across the assembled page. Purifying the assembled output again in batches
/// returns the same bytes.
fn purify_wiki_with(
    input: &str,
    escape_oversized: bool,
    purify: &mut impl FnMut(&str, bool) -> DomainResult<String>,
) -> DomainResult<WikiPass> {
    let mut pass = purify_wiki_pass(input, escape_oversized, purify)?;
    let Some(tree) = pass.tree.as_ref().filter(|_| !escape_oversized) else {
        return Ok(pass);
    };

    // Rejoining repaired markup can change which serialization the next
    // pass uses. For example, a discarded transport attribute can leave the
    // whole page free of transport markers. Return a fixed point of the
    // normal preparation path under the same resource limits.
    const MAX_RECHECKS: usize = 3;
    let mut reserialized = false;
    for _ in 0..MAX_RECHECKS {
        let next = purify_wiki_pass(&pass.html, false, purify)?;
        if next.html == pass.html {
            // The first join was already parsed in the reader's context.
            // If a recheck changed its bytes, verify the final tree again.
            if reserialized {
                tree.verify(&pass.html)?;
            }
            return Ok(pass);
        }
        reserialized = true;
        pass.html = next.html;
    }
    Err(laravel_rust_purifier::PurifierError::UnstableFragment.into())
}

fn purify_wiki_pass(
    input: &str,
    escape_oversized: bool,
    purify: &mut impl FnMut(&str, bool) -> DomainResult<String>,
) -> DomainResult<WikiPass> {
    use laravel_rust_purifier::PurifierError;

    let transport = wiki_uses_transport(input);
    let mut clean = |html: &str| purify(html, transport);
    if input.len() <= PURIFIER_BYTES {
        match clean(input) {
            Err(DomainError::Html(PurifierError::ResourceLimit)) => {}
            result => {
                return result.map(|html| WikiPass {
                    html,
                    batched: false,
                    tree: None,
                });
            }
        }
    }
    let (document, unrepaired) = wiki_fragment::parse(input, true);
    wiki_fragment::restore_initial_line_feeds(&document);
    let output = purify_wiki_children(
        document.html_root(),
        &mut Vec::new(),
        escape_oversized,
        !unrepaired,
        &mut clean,
    )?;
    let html = unique_wiki_ids(output.html);
    let mut tree = output.tree;
    if let Some(tree) = &mut tree {
        tree.deduplicate_ids();
        tree.verify(&html)?;
    }
    Ok(WikiPass {
        html,
        batched: true,
        tree,
    })
}

pub(crate) fn wiki_parses_without_repairs(input: &str) -> bool {
    wiki_fragment::parse(input, true).1
}

pub(crate) fn purify_wiki_with_test_limit(input: &str, nodes: usize) -> DomainResult<String> {
    checked_wiki_write(purify_wiki_with(
        input,
        false,
        &mut wiki_clean_with_node_limit(nodes),
    )?)
}

fn wiki_clean_with_node_limit(nodes: usize) -> impl FnMut(&str, bool) -> DomainResult<String> {
    move |html, transport| {
        let doc = dom_query::Document::fragment(html);
        if doc.html_root().descendants_it().count() > nodes {
            return Err(laravel_rust_purifier::PurifierError::ResourceLimit.into());
        }
        purify_wiki_batch(html, transport)
    }
}

struct WikiShell {
    name: String,
    start: String,
    end: String,
}

struct WikiBlock<'a> {
    node: dom_query::NodeRef<'a>,
    html: html5ever::tendril::StrTendril,
}

#[derive(Default)]
struct PurifiedWiki {
    start_tags: Vec<String>,
    html: String,
    tree: Option<wiki_fragment::ExpectedTree>,
}

impl PurifiedWiki {
    fn append(
        &mut self,
        start_tags: Vec<String>,
        html: &str,
        tree: Option<wiki_fragment::ExpectedTree>,
    ) -> DomainResult<()> {
        if self.start_tags.is_empty() {
            self.start_tags = start_tags;
        } else if self.start_tags != start_tags {
            return Err(laravel_rust_purifier::PurifierError::ResourceLimit.into());
        }
        self.html.push_str(html);
        if let Some(tree) = tree {
            if let Some(current) = &mut self.tree {
                current.graft(tree);
            } else {
                self.tree = Some(tree);
            }
        }
        Ok(())
    }
}

fn purify_wiki_children(
    parent: dom_query::NodeRef<'_>,
    chain: &mut Vec<WikiShell>,
    escape_oversized: bool,
    compare_tree: bool,
    purify: &mut impl FnMut(&str) -> DomainResult<String>,
) -> DomainResult<PurifiedWiki> {
    // Leave room for HTML parser scaffolding and for expansion during the
    // checkbox/diagram transport and the purifier's normalization passes.
    const BATCH_BYTES: usize = PURIFIER_BYTES * 3 / 4;
    const BATCH_NODES: usize = PURIFIER_NODES * 3 / 4;

    let mut output = PurifiedWiki::default();
    let mut batch = Vec::new();
    let (mut bytes, mut nodes) = (0, 0);
    for node in parent.children_it(false) {
        // The purifier charges the serialized bytes, including entity escapes.
        // A BOM guard, when needed, also counts toward its input limit.
        let html = node
            .try_html()
            .ok_or(laravel_rust_purifier::PurifierError::ResourceLimit)?;
        let block_nodes = 1 + node.descendants_it().take(PURIFIER_NODES).count();
        if !batch.is_empty() && (bytes + html.len() > BATCH_BYTES || nodes + block_nodes > BATCH_NODES) {
            append_purified_blocks(&batch, chain, escape_oversized, compare_tree, purify, &mut output)?;
            batch.clear();
            (bytes, nodes) = (0, 0);
        }
        bytes += html.len();
        nodes += block_nodes;
        batch.push(WikiBlock { node, html });
    }
    if !batch.is_empty() {
        append_purified_blocks(&batch, chain, escape_oversized, compare_tree, purify, &mut output)?;
    }
    Ok(output)
}

fn append_purified_blocks(
    blocks: &[WikiBlock<'_>],
    chain: &mut Vec<WikiShell>,
    escape_oversized: bool,
    compare_tree: bool,
    purify: &mut impl FnMut(&str) -> DomainResult<String>,
    output: &mut PurifiedWiki,
) -> DomainResult<()> {
    use laravel_rust_purifier::PurifierError;

    let mut input = String::new();
    for shell in chain.iter() {
        input.push_str(&shell.start);
    }
    for block in blocks {
        input.push_str(&block.html);
    }
    for shell in chain.iter().rev() {
        input.push_str(&shell.end);
    }
    // A literal FEFF at byte zero is consumed by html5ever, including on
    // the purifier's internal reparses. It can reach byte zero after a
    // comment or a disallowed element is removed. Protect it with a space
    // that the wiki policy preserves, then remove only that space.
    // A serialized text prefix survives both cleaners, including whitespace
    // and entity escapes. Only markup can disappear and expose a later FEFF.
    let may_expose_bom = chain.is_empty()
        && !output.html.is_empty()
        && (input.starts_with('\u{feff}') || (input.starts_with('<') && input.contains('\u{feff}')));
    let mut leading_boms = "";
    if may_expose_bom && input.len() == PURIFIER_BYTES && blocks.len() == 1 && blocks[0].node.is_text() {
        // For a full-size text piece, keep leading FEFFs out of the byte
        // stream entirely. The remaining serialized text is safe to purify,
        // and these characters are interior text in the assembled page.
        let text = blocks[0].html.as_ref();
        leading_boms = &text[..text.len() - text.trim_start_matches('\u{feff}').len()];
        input.drain(..leading_boms.len());
    }
    let protect_bom = may_expose_bom && leading_boms.is_empty();
    if protect_bom {
        input.insert(0, ' ');
    }
    match purify(&input) {
        Ok(mut clean) => {
            clean.insert_str(0, leading_boms);
            let serialized = if protect_bom {
                clean.strip_prefix(' ').ok_or(PurifierError::UnstableFragment)?
            } else {
                &clean
            };
            let doc = compare_tree.then(|| wiki_fragment::reader_fragment(&clean));
            let (start_tags, body) = purified_wiki_context(serialized, chain, doc.as_ref())?;
            let tree = doc
                .as_ref()
                .map(|doc| wiki_fragment::ExpectedTree::piece(doc, chain, protect_bom));
            output.append(start_tags, body, tree)?;
        }
        // The purifier also has token, depth and output limits; DOM node and
        // byte counts cannot predict every refusal. Retry at block boundaries.
        Err(DomainError::Html(PurifierError::ResourceLimit)) if blocks.len() > 1 => {
            drop(input);
            let (left, right) = blocks.split_at(blocks.len() / 2);
            append_purified_blocks(left, chain, escape_oversized, compare_tree, purify, output)?;
            append_purified_blocks(right, chain, escape_oversized, compare_tree, purify, output)?;
        }
        Err(DomainError::Html(PurifierError::ResourceLimit)) => {
            drop(input);
            let block = &blocks[0];
            match split_wiki_element(block, chain, compare_tree, purify) {
                Ok(clean) => output.append(clean.start_tags, &clean.html, clean.tree)?,
                Err(_) if escape_oversized => {
                    let escaped = escape_wiki_text(&block.html);
                    let tree = compare_tree.then(|| {
                        let doc = wiki_fragment::reader_fragment(&escaped);
                        wiki_fragment::ExpectedTree::piece(&doc, chain, false)
                    });
                    output.append(Vec::new(), &escaped, tree)?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

// Every joined piece is complete purifier output in the same element context,
// and every retained start tag comes from the purifier too. Readers purify again.
fn split_wiki_element(
    block: &WikiBlock<'_>,
    chain: &mut Vec<WikiShell>,
    compare_tree: bool,
    purify: &mut impl FnMut(&str) -> DomainResult<String>,
) -> DomainResult<PurifiedWiki> {
    use laravel_rust_purifier::PurifierError::ResourceLimit;

    const MAX_SHELLS: usize = 8;
    if chain.len() >= MAX_SHELLS
        || block.node.has_name("pre")
        || block.node.has_name("listing")
        || block.node.children_it(false).next().is_none()
    {
        return Err(ResourceLimit.into());
    }
    let name = block.node.node_name().ok_or(ResourceLimit)?;
    let start = wiki_start_tag(&block.html).ok_or(ResourceLimit)?.to_owned();
    let end = format!("</{name}>");
    chain.push(WikiShell {
        name: name.into(),
        start,
        end,
    });
    let result = purify_wiki_children(block.node, chain, false, compare_tree, purify);
    let shell = chain.pop().ok_or(ResourceLimit)?;
    let mut clean = result?;
    let start = clean.start_tags.pop().ok_or(ResourceLimit)?;
    clean.html.insert_str(0, &start);
    clean.html.push_str(&shell.end);
    if let Some(tree) = &mut clean.tree {
        tree.close_shell();
    }
    Ok(clean)
}

fn escape_wiki_text(html: &str) -> String {
    let mut escaped = String::new();
    for ch in html.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn purified_wiki_context<'a>(
    mut html: &'a str,
    chain: &[WikiShell],
    doc: Option<&dom_query::Document>,
) -> DomainResult<(Vec<String>, &'a str)> {
    use laravel_rust_purifier::PurifierError::ResourceLimit;

    if chain.is_empty() {
        return Ok((Vec::new(), html));
    }
    let parsed;
    let doc = if let Some(doc) = doc {
        doc
    } else {
        parsed = dom_query::Document::fragment(html);
        &parsed
    };
    let mut parent = doc.html_root();
    let mut start_tags = Vec::with_capacity(chain.len());
    for shell in chain {
        let mut children = parent
            .children_it(false)
            .filter(|child| !(child.is_text() && child.text().chars().all(is_html_space)));
        let element = children.next().ok_or(ResourceLimit)?;
        if !element.is_element() || !element.has_name(&shell.name) || children.next().is_some() {
            return Err(ResourceLimit.into());
        }
        parent = element;

        // Validate the DOM path above, then retain the purifier's exact bytes.
        // Checking both ends also rejects implicit or omitted wrapper tags.
        html = html.trim_matches(is_html_space);
        let start = wiki_start_tag(html).ok_or(ResourceLimit)?;
        html = html[start.len()..]
            .strip_suffix(&shell.end)
            .ok_or(ResourceLimit)?;
        start_tags.push(start.to_owned());
    }
    Ok((start_tags, html))
}

fn is_html_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

// Both serializers quote attribute values with double quotes. A greater-than
// sign inside such a value is part of the parsed attribute, not the tag boundary.
fn wiki_start_tag(html: &str) -> Option<&str> {
    if !html.starts_with('<') {
        return None;
    }
    let mut quoted = false;
    for (index, byte) in html.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b'>' if !quoted => return Some(&html[..=index]),
            _ => {}
        }
    }
    None
}

// Purifier 0.3 scopes its ID set to one call and has no ID blacklist. With
// empty-element removal disabled, dropping a repeated ID only changes the
// attribute. Walk the joined, already sanitized serialization, so a retained
// shell is visited once and no DOM reserialization changes unrelated bytes.
fn unique_wiki_ids(html: String) -> String {
    if !html.contains(" id=\"") {
        return html;
    }
    let mut ids = HashSet::new();
    let mut output = String::new();
    let mut kept = 0;
    for (attribute, value) in wiki_id_attributes(&html) {
        if !ids.insert(value) {
            output.push_str(&html[kept..attribute.start]);
            kept = attribute.end;
        }
    }
    if kept == 0 {
        return html;
    }
    output.push_str(&html[kept..]);
    output
}

// Both wiki serializers use a space before attributes and quote their values.
// ID values in this already purified HTML are ASCII and need no decoding.
fn wiki_id_attributes(html: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str)> {
    let mut rest = html;
    std::iter::from_fn(move || {
        while let Some(open) = rest.find('<') {
            rest = &rest[open..];
            let tag = wiki_start_tag(rest)?;
            let mut quoted = tag.split('"');
            let mut offset = html.len() - rest.len();
            rest = &rest[tag.len()..];
            while let (Some(prefix), Some(value)) = (quoted.next(), quoted.next()) {
                offset += prefix.len() + 1;
                if prefix.ends_with(" id=") {
                    let end = offset + value.len() + 1;
                    return Some((offset - " id=\"".len()..end, value));
                }
                offset += value.len() + 1;
            }
        }
        None
    })
}

pub(crate) fn retained_wiki_ids(html: &str) -> impl Iterator<Item = &str> {
    wiki_id_attributes(html).map(|(_, id)| id)
}

// The published purifier deliberately drops form controls and only accepts custom
// attributes in inert namespaces. Transport the two wiki data fields and
// restore fixed disabled controls and serialized DOM attributes after sanitizing.
pub(crate) fn purify_wiki_unbatched(input: &str) -> DomainResult<String> {
    purify_wiki_batch(input, wiki_uses_transport(input))
}

fn wiki_uses_transport(page: &str) -> bool {
    // Use the same serialization in every batch, including those with no
    // controls of their own.
    let lowercase = page.to_ascii_lowercase();
    ["<input", "drawio-diagram", "data-oxshelf-"]
        .iter()
        .any(|needle| lowercase.contains(needle))
}

fn purify_wiki_batch(input: &str, transport: bool) -> DomainResult<String> {
    if input.len() > PURIFIER_BYTES {
        return Err(laravel_rust_purifier::PurifierError::ResourceLimit.into());
    }
    if !transport {
        return Ok(wiki_purifier()?.clean(input, None)?);
    }
    use dom_query::Document;
    let document = Document::fragment(input);
    wiki_fragment::restore_initial_line_feeds(&document);
    document
        .select("[data-oxshelf-checkbox], [data-oxshelf-diagram]")
        .remove_attrs(&["data-oxshelf-checkbox", "data-oxshelf-diagram"]);
    for node in document.select("div[drawio-diagram]").nodes() {
        if let Some(value) = node.attr("drawio-diagram") {
            node.set_attr("data-oxshelf-diagram", &value);
            node.remove_attr("drawio-diagram");
        }
    }
    for node in document.select("input[type]").nodes() {
        if node
            .attr("type")
            .is_some_and(|kind| kind.eq_ignore_ascii_case("checkbox"))
        {
            node.replace_with_html(if node.has_attr("checked") {
                "<span data-oxshelf-checkbox=\"checked\"></span>"
            } else {
                "<span data-oxshelf-checkbox=\"unchecked\"></span>"
            });
        }
    }
    let cleaned = wiki_purifier()?.clean(&document.select("html").inner_html(), None)?;
    let document = Document::fragment(cleaned.as_str());
    wiki_fragment::restore_initial_line_feeds(&document);
    for node in document.select("div[data-oxshelf-diagram]").nodes() {
        if let Some(value) = node.attr("data-oxshelf-diagram") {
            node.set_attr("drawio-diagram", &value);
            node.remove_attr("data-oxshelf-diagram");
        }
    }
    for node in document.select("span[data-oxshelf-checkbox]").nodes() {
        node.replace_with_html(
            if node
                .attr("data-oxshelf-checkbox")
                .is_some_and(|v| v.as_ref() == "checked")
            {
                "<input type=\"checkbox\" checked=\"checked\" disabled=\"disabled\">"
            } else {
                "<input type=\"checkbox\" disabled=\"disabled\">"
            },
        );
    }
    Ok(document.select("html").inner_html().into())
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
                "a[href|title|rel|target],abbr[title],b,blockquote[cite|id],br,caption,code[class],col[span],colgroup[span],",
                "dd,del[class],details[open|id],div[class|id|style|data-oxshelf-diagram],dl,dt,em,figcaption,figure[class],",
                "h1[id],h2[id],h3[id],h4[id],h5[id],h6[id],hr,i,img[src|alt|width|height|title],ins[class],kbd,",
                "li[value|class],mark,ol[start|reversed|id],p[id|style|class],pre[class|id],q[cite],s,samp,small,",
                "span[class|style|id|data-oxshelf-checkbox],strong,sub,summary,sup,table[class|style|id],tbody,td[colspan|rowspan|style],",
                "tfoot,th[colspan|rowspan|scope|style],thead,tr,u,ul[id|class],var"
            ))),
            ("Attr.EnableID".into(), json!(true)),
            ("Attr.AllowedFrameTargets".into(), json!(["_blank", "_self"])),
            ("CSS.AllowedProperties".into(), json!(["color","background-color","font-weight","font-style","text-decoration","text-align","padding-left"])),
        ]);
        let config = PurifierConfig::from_settings(Some(&json!({
            "settings": {
                "custom_attributes": [
                    ["div", "data-oxshelf-diagram", "Text"],
                    ["span", "data-oxshelf-checkbox", "Enum#checked,unchecked"]
                ]
            }
        })))?;
        Purifier::new(Some(config.with_profile("default", policy)))
    }).as_ref().map_err(Clone::clone)
}

pub(crate) fn plain_text(html: &str) -> String {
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
    let text = tokenizer.sink.text.into_inner();
    crate::references::blank_include_tags(&text)
        .trim()
        .chars()
        .filter(|&c| {
            let repeated = previous_newline && c == '\n';
            previous_newline = c == '\n';
            !repeated
        })
        .collect()
}

/// A field that can be left unchanged or explicitly replaced.
///
/// ```
/// use oxshelf_core::entities::FieldUpdate;
/// let clear_template: FieldUpdate<Option<u64>> = FieldUpdate::Set(None);
/// ```
#[derive(Clone, Copy, Default)]
pub enum FieldUpdate<T> {
    /// Preserve the stored value.
    #[default]
    Keep,
    /// Replace the stored value.
    Set(T),
}

struct CopyRow<'a> {
    name: &'a str,
    book: Option<u64>,
    chapter: Option<u64>,
    priority: Option<u32>,
}

/// Full input for a shelf, book or chapter.
#[derive(Default)]
pub struct ContainerInput<'a> {
    /// Display name.
    pub name: &'a str,
    /// Rich description.
    pub description_html: &'a str,
    /// Default page template. Keep the existing value or set a template ID or no template.
    pub default_template_id: FieldUpdate<Option<u64>>,
    /// Optional cover image.
    pub image_id: Option<u32>,
    /// Optional sorting rule.
    pub sort_rule_id: Option<u32>,
    /// Replacement tags when supplied, including an explicit empty list.
    pub tags: Option<Vec<crate::collaboration::Tag>>,
}

/// Fields supplied in a partial API container write.
///
/// ```
/// use oxshelf_core::entities::ContainerPatch;
/// let rename = ContainerPatch { name: Some("New title"), ..Default::default() };
/// assert!(rename.description_html.is_none());
/// ```
#[derive(Default)]
pub struct ContainerPatch<'a> {
    /// New name, or keep the locked entity's name.
    pub name: Option<&'a str>,
    /// Plain-text description when the caller supplied plain text instead of HTML.
    pub description: Option<&'a str>,
    /// New rich description, or keep both stored description fields when both inputs are omitted.
    pub description_html: Option<&'a str>,
    /// Template assignment, including an explicit clear.
    pub default_template_id: FieldUpdate<Option<u64>>,
    /// New tags, or keep existing tags.
    pub tags: Option<&'a [crate::collaboration::Tag]>,
}

pub(crate) enum ContainerWrite<'a> {
    Full(&'a ContainerInput<'a>),
    Api(&'a ContainerPatch<'a>),
}

impl<'a> ContainerWrite<'a> {
    fn name(&self) -> Option<&'a str> {
        match self {
            Self::Full(input) => Some(input.name),
            Self::Api(input) => input.name,
        }
    }

    fn tags(&self) -> Option<&'a [crate::collaboration::Tag]> {
        match self {
            Self::Full(input) => input.tags.as_deref(),
            Self::Api(input) => input.tags,
        }
    }
}

/// Destination and display name for a new copy.
///
/// ```
/// use oxshelf_core::entities::CopyInput;
/// let copy = CopyInput { name: "New chapter", book_id: Some(12), chapter_id: None };
/// ```
pub struct CopyInput<'a> {
    /// Name of the copied root. Descendants keep their names.
    pub name: &'a str,
    /// Destination book for pages and chapters. Omit for a book copy.
    pub book_id: Option<u64>,
    /// Optional destination chapter for a page copy.
    pub chapter_id: Option<u64>,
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

/// A visible listing entry with a bounded plain-text excerpt, but no rich body.
///
/// ```
/// # fn label(row: &oxshelf_core::entities::EntityMeta) -> &str {
/// &row.entity.name
/// # }
/// ```
#[derive(FromRow)]
pub struct EntityMeta {
    /// Identity, hierarchy and timestamps.
    #[sqlx(flatten)]
    pub entity: Entity,
    /// Parent book slug for child links.
    pub book_slug: Option<String>,
    /// Unpublished state for navigation.
    pub draft: bool,
    /// SQL-truncated plain text for list views.
    pub excerpt: String,
}
crate::db::row_projection!(EntityMeta {
    entity => (flatten),
    book_slug,
    draft,
    excerpt,
});

/// Allowlisted sort columns for visible entity listings.
///
/// ```
/// use oxshelf_core::entities::ListingSort;
/// let sort = ListingSort::Updated;
/// ```
#[derive(Clone, Copy)]
pub enum ListingSort {
    /// Display name.
    Name,
    /// Creation time.
    Created,
    /// Last update time.
    Updated,
}

impl ListingSort {
    fn column(self) -> &'static str {
        match self {
            Self::Name => "e.name",
            Self::Created => "e.created_at",
            Self::Updated => "e.updated_at",
        }
    }
}

/// A recent activity attached to an entity that the viewer can open.
///
/// ```
/// # fn event(row: &oxshelf_core::entities::VisibleActivity) -> &str {
/// &row.event
/// # }
/// ```
#[derive(FromRow)]
pub struct VisibleActivity {
    /// Entity metadata, without its body.
    #[sqlx(flatten)]
    pub target: EntityMeta,
    /// Translation key for the event.
    pub event: String,
    /// Time of the event.
    pub happened_at: Option<time::OffsetDateTime>,
}
crate::db::row_projection!(VisibleActivity {
    target => (flatten),
    event,
    happened_at,
});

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
    ///
    /// ```no_run
    /// # async fn example(history: &oxshelf_core::entities::SlugHistory<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let id = history.lookup_entity_id_using_slugs(actor, oxshelf_core::models::EntityType::Book, "old-slug", None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn lookup_entity_id_using_slugs(
        &self,
        user: &UserContext,
        kind: EntityType,
        slug: &str,
        parent_slug: Option<&str>,
    ) -> DomainResult<Option<u64>> {
        let history = self.0.table("slug_history");
        let mut q = QueryBuilder::new(format!(
            "SELECT r.entity_id FROM (SELECT id,sluggable_id AS entity_id,sluggable_type AS entity_type,slug,parent_slug FROM {history}) r WHERE r.entity_type="
        ));
        q.push_bind(kind.as_str()).push(" AND ");
        let dialect = self.0.kind();
        dialect.slug_matches(&mut q, "r.slug", slug);
        if let Some(parent_slug) = parent_slug.filter(|s| !s.is_empty()) {
            q.push(" AND ");
            dialect.slug_matches(&mut q, "r.parent_slug", parent_slug);
        }
        PermissionApplicator::new(self.0, user).restrict_entity_relation_sql(&mut q);
        q.push(" ORDER BY r.id DESC LIMIT 1");
        Ok(q.build_query_scalar().fetch_optional(&self.0.pool).await?)
    }

    pub(crate) async fn record(&self, db: &mut DbConn, entity: &Entity) -> DomainResult<()> {
        if entity.slug.is_empty() {
            return Ok(());
        }
        let history = self.0.table("slug_history");
        let table = self.0.table("entities");
        let parent = self.0.book_slug(db, entity.book_id).await?;
        let latest: Option<(String, Option<String>)> = crate::db::query_as(AssertSqlSafe(format!("SELECT slug,parent_slug FROM {history} WHERE sluggable_id=? AND sluggable_type=? ORDER BY id DESC LIMIT 1")))
            .bind(entity.key.id).bind(entity.key.kind.as_str()).fetch_optional(&mut *db).await?;
        if latest == Some((entity.slug.clone(), parent.clone())) {
            return Ok(());
        }
        crate::db::query(AssertSqlSafe(format!("INSERT INTO {history} (sluggable_type,sluggable_id,slug,parent_slug,created_at,updated_at) VALUES (?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")))
            .bind(entity.key.kind.as_str()).bind(entity.key.id).bind(&entity.slug).bind(parent).execute(&mut *db).await?;
        if entity.key.kind == EntityType::Book {
            crate::db::query(AssertSqlSafe(format!("INSERT INTO {history} (sluggable_type,sluggable_id,slug,parent_slug,created_at,updated_at) SELECT type,id,slug,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM {table} WHERE book_id=? AND type IN (?,?)")))
                .bind(&entity.slug).bind(entity.key.id).bind("page").bind("chapter").execute(&mut *db).await?;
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

    pub(crate) async fn book_slug(&self, db: &mut DbConn, book: Option<u64>) -> sqlx::Result<Option<String>> {
        let Some(id) = book else {
            return Ok(None);
        };
        let entities = self.table("entities");
        crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT slug FROM {entities} WHERE id=? AND type=?"
        )))
        .bind(id)
        .bind("book")
        .fetch_optional(&mut *db)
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
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::models::EntityType;
    /// let page = repo.visible_by_slug(actor, EntityType::Page, "Start-Here", Some(42)).await?;
    /// # Ok(())
    /// # }
    /// ```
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

    pub(crate) async fn visible_media_page(
        &self,
        actor: &UserContext,
        id: u64,
        strict: bool,
    ) -> DomainResult<Entity> {
        self.visible_media_page_scoped_on(&mut self.pool.acquire().await?, actor, id, strict)
            .await
    }

    pub(crate) async fn visible_media_page_scoped_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        strict: bool,
    ) -> DomainResult<Entity> {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut query = QueryBuilder::new(format!(
            "SELECT e.* FROM {entities} e JOIN {pages} p ON p.page_id=e.id \
             LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL \
             WHERE e.type='page' AND e.deleted_at IS NULL AND e.id="
        ));
        query.push_bind(id);
        let access = PermissionApplicator::new(self, actor);
        access.restrict_media_page_sql(&mut query);
        if strict {
            access.restrict_page_chapter_sql(&mut query);
        }
        query
            .build_query_as()
            .fetch_optional(&mut *db)
            .await?
            .ok_or(DomainError::NotFound)
    }

    pub(crate) async fn visible_api_media_page_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
    ) -> DomainResult<Entity> {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut query = QueryBuilder::new(format!(
            "SELECT e.* FROM {entities} e JOIN {pages} p ON p.page_id=e.id \
             WHERE e.type='page' AND e.deleted_at IS NULL AND e.id="
        ));
        query.push_bind(id);
        PermissionApplicator::new(self, actor).restrict_api_media_page_sql(&mut query);
        query
            .build_query_as()
            .fetch_optional(&mut *db)
            .await?
            .ok_or(DomainError::NotFound)
    }

    async fn visible_select(
        &self,
        actor: &UserContext,
        kind: EntityType,
        id: Option<u64>,
        slug: Option<&str>,
        book: Option<u64>,
    ) -> DomainResult<Vec<Entity>> {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut q = QueryBuilder::new(format!("SELECT e.* FROM {entities} e"));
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
            q.push(" AND ");
            self.kind().slug_matches(&mut q, "e.slug", slug);
        }
        if let Some(book) = book {
            q.push(" AND e.book_id=").push_bind(book);
        }
        let access = PermissionApplicator::new(self, actor);
        access.restrict_entity_sql(&mut q);
        if kind == EntityType::Page {
            access.restrict_drafts_sql(&mut q);
        }
        q.push(" ORDER BY e.priority")
            .push(self.kind().asc())
            .push(",e.id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    pub(crate) fn metadata_from(&self, select: &str, activity: bool) -> QueryBuilder {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut query = QueryBuilder::new(format!(
            "SELECT {select} FROM {entities} e LEFT JOIN {pages} p ON e.type='page' AND p.page_id=e.id LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL"
        ));
        if activity {
            let log = self.table("activities");
            query.push(format!(
                " JOIN {log} a ON a.loggable_id=e.id AND a.loggable_type=e.type"
            ));
        }
        query.push(" WHERE e.deleted_at IS NULL");
        query
    }

    /// Lists one SQL-sorted page of published entities without their full bodies.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::{entities::ListingSort, models::EntityType};
    /// let page = repo.visible_entities_page(actor, EntityType::Book, (ListingSort::Name, false), 25, 0).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_entities_page(
        &self,
        actor: &UserContext,
        kind: EntityType,
        sort: (ListingSort, bool),
        limit: u32,
        offset: u64,
    ) -> DomainResult<Vec<EntityMeta>> {
        let containers = self.table("entity_container_data");
        let select = format!(
            "e.*,b.slug AS book_slug,FALSE AS draft,COALESCE(SUBSTRING(p.text,1,140),(SELECT SUBSTRING(c.description,1,140) FROM {containers} c WHERE c.entity_id=e.id AND c.entity_type=e.type),'') AS excerpt"
        );
        let mut query = self.metadata_from(&select, false);
        query
            .push(" AND e.type=")
            .push_bind(kind.as_str())
            .push(" AND (e.type<>'page' OR p.draft=FALSE)");
        let access = PermissionApplicator::new(self, actor);
        access.restrict_navigation_sql(&mut query);
        query
            .push(" ORDER BY ")
            .push(sort.0.column())
            .push(if sort.1 {
                self.kind().desc()
            } else {
                self.kind().asc()
            })
            .push(",e.id ASC LIMIT ")
            .push_bind(limit.min(1001))
            .push(" OFFSET ")
            .push_bind(offset);
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Lists visible navigation nodes in tree order without fetching page or chapter bodies.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let nodes = repo.visible_book_tree_meta(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_book_tree_meta(
        &self,
        actor: &UserContext,
        book: u64,
    ) -> DomainResult<Vec<EntityMeta>> {
        let mut query = self.metadata_from(
            "e.*,b.slug AS book_slug,COALESCE(p.draft,FALSE) AS draft,'' AS excerpt",
            false,
        );
        query
            .push(" AND e.type IN ('chapter','page') AND e.book_id=")
            .push_bind(book);
        let access = PermissionApplicator::new(self, actor);
        access.restrict_navigation_sql(&mut query);
        access.restrict_drafts_sql(&mut query);
        query
            .push(" ORDER BY draft DESC,e.priority")
            .push(self.kind().asc())
            .push(",e.id");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Counts and lists recent published content created by a profile user, scoped to the viewer.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::models::EntityType;
    /// let (count, recent) = repo.visible_profile_content(actor, 1, EntityType::Page).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_profile_content(
        &self,
        actor: &UserContext,
        creator: u32,
        kind: EntityType,
    ) -> DomainResult<(i64, Vec<EntityMeta>)> {
        let scope = |query: &mut QueryBuilder| {
            query
                .push(" AND e.created_by=")
                .push_bind(creator)
                .push(" AND e.type=")
                .push_bind(kind.as_str())
                .push(" AND (e.type<>'page' OR p.draft=FALSE)");
            PermissionApplicator::new(self, actor).restrict_navigation_sql(query);
        };
        let mut count = self.metadata_from("COUNT(*)", false);
        scope(&mut count);
        let count = count.build_query_scalar().fetch_one(&self.pool).await?;
        let mut rows = self.metadata_from("e.*,b.slug AS book_slug,FALSE AS draft,'' AS excerpt", false);
        scope(&mut rows);
        rows.push(" ORDER BY e.created_at")
            .push(self.kind().desc())
            .push(",e.id DESC LIMIT 10");
        Ok((count, rows.build_query_as().fetch_all(&self.pool).await?))
    }

    /// Lists recent visible entity activity, excluding non-entity events and draft pages.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let activity = repo.visible_profile_activity(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_profile_activity(
        &self,
        actor: &UserContext,
        user: u32,
    ) -> DomainResult<Vec<VisibleActivity>> {
        let mut query = self.metadata_from(
            "e.*,b.slug AS book_slug,FALSE AS draft,'' AS excerpt,a.type AS event,a.created_at AS happened_at", true);
        query
            .push(" AND a.user_id=")
            .push_bind(user)
            .push(" AND (e.type<>'page' OR p.draft=FALSE)");
        PermissionApplicator::new(self, actor).restrict_navigation_sql(&mut query);
        query
            .push(" ORDER BY a.created_at")
            .push(self.kind().desc())
            .push(",a.id DESC LIMIT 20");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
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

    async fn visible_container<T: crate::db::FromDbRow + Unpin + Send>(
        &self,
        actor: &UserContext,
        key: EntityKey,
    ) -> DomainResult<Option<T>> {
        let e = self.table("entities");
        let c = self.table("entity_container_data");
        let mut q = QueryBuilder::new(format!(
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
        Ok(self
            .page_link_query(actor, id, false)
            .await?
            .map(|link| link.page))
    }

    /// Resolves `/link/{id}` without exposing deleted pages or other users' drafts.
    pub async fn resolve_link(&self, actor: &UserContext, id: u64) -> DomainResult<Option<PageLink>> {
        self.page_link_query(actor, id, true).await
    }

    async fn page_link_query(
        &self,
        actor: &UserContext,
        id: u64,
        require_book: bool,
    ) -> DomainResult<Option<PageLink>> {
        #[derive(sqlx::FromRow)]
        struct LinkRow {
            #[sqlx(flatten)]
            page: Page,
            book_slug: String,
        }
        crate::db::row_projection!(LinkRow {
            page => (flatten),
            book_slug,
        });
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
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
        if require_book {
            access.restrict_book_sql(&mut q);
        }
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
            .create_container(
                actor,
                EntityType::Shelf,
                None,
                ContainerWrite::Full(input),
                None,
                None,
            )
            .await?;
        self.shelf(id).await?.ok_or(DomainError::NotFound)
    }

    /// Creates a shelf and sets its ordered books atomically.
    ///
    /// ```no_run
    /// # async fn create(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let input = oxshelf_core::entities::ContainerInput { name: "Shelf", ..Default::default() };
    /// let shelf = repo.create_shelf_with_books(actor, &input, &[1, 2]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_shelf_with_books(
        &self,
        actor: &UserContext,
        input: &ContainerInput<'_>,
        books: &[u64],
    ) -> DomainResult<Shelf> {
        let id = self
            .create_container(
                actor,
                EntityType::Shelf,
                None,
                ContainerWrite::Full(input),
                Some(books),
                None,
            )
            .await?;
        self.shelf(id).await?.ok_or(DomainError::NotFound)
    }

    /// Creates a shelf with book memberships and an optional cover image in one transaction.
    pub async fn create_shelf_with_books_and_cover(
        &self,
        actor: &UserContext,
        disks: &crate::media::MediaStorage,
        input: &ContainerInput<'_>,
        books: &[u64],
        cover: Option<crate::media::PreparedCover>,
    ) -> DomainResult<Shelf> {
        if cover.is_some() && input.image_id.is_some() {
            return Err(DomainError::Invalid(
                "cannot specify both image_id and a cover upload",
            ));
        }
        let images = crate::media::ImageService::new(self, disks);
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<u64> = async {
            let mut tx = self.begin_domain().await?;
            let (id, activity) = self
                .create_container_on(
                    &mut tx,
                    actor,
                    EntityType::Shelf,
                    None,
                    ContainerWrite::Full(input),
                    (Some(books), None),
                )
                .await?;
            if let Some(cover) = cover {
                images
                    .change_cover_on(
                        &mut tx,
                        actor,
                        EntityKey::new(id, EntityType::Shelf),
                        Some(cover),
                        &mut created,
                    )
                    .await?;
            }
            commit_attempted = true;
            self.commit_with_activities(tx, [&activity]).await?;
            Ok(id)
        }
        .await;
        match result {
            Ok(id) => self.shelf(id).await?.ok_or(DomainError::NotFound),
            Err(error) => {
                if commit_attempted {
                    images.clean_created_after_uncertain_commit(&created).await;
                } else {
                    images.clean_created(&created).await;
                }
                Err(error)
            }
        }
    }

    /// Creates a book, optionally attaches it to a shelf, and saves its cover image in one transaction.
    pub async fn create_book_with_cover(
        &self,
        actor: &UserContext,
        disks: &crate::media::MediaStorage,
        input: &ContainerInput<'_>,
        shelf_id: Option<u64>,
        cover: Option<crate::media::PreparedCover>,
    ) -> DomainResult<Book> {
        if cover.is_some() && input.image_id.is_some() {
            return Err(DomainError::Invalid(
                "cannot specify both image_id and a cover upload",
            ));
        }
        let images = crate::media::ImageService::new(self, disks);
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<u64> = async {
            let mut tx = self.begin_domain().await?;
            if let Some(shelf) = shelf_id {
                let shelf_row = self
                    .lock_entity(&mut tx, EntityKey::new(shelf, EntityType::Shelf))
                    .await?;
                let access = PermissionApplicator::new(self, actor);
                access.require(&mut tx, &shelf_row, Permission::View).await?;
                access.require(&mut tx, &shelf_row, Permission::Update).await?;
            }
            let (id, activity) = self
                .create_container_on(
                    &mut tx,
                    actor,
                    EntityType::Book,
                    None,
                    ContainerWrite::Full(input),
                    (None, None),
                )
                .await?;
            if let Some(shelf) = shelf_id {
                self.edit_memberships_on(&mut tx, actor, shelf, &[id], true)
                    .await?;
            }
            if let Some(cover) = cover {
                images
                    .change_cover_on(
                        &mut tx,
                        actor,
                        EntityKey::new(id, EntityType::Book),
                        Some(cover),
                        &mut created,
                    )
                    .await?;
            }
            commit_attempted = true;
            self.commit_with_activities(tx, [&activity]).await?;
            Ok(id)
        }
        .await;
        match result {
            Ok(id) => self.book(id).await?.ok_or(DomainError::NotFound),
            Err(error) => {
                if commit_attempted {
                    images.clean_created_after_uncertain_commit(&created).await;
                } else {
                    images.clean_created(&created).await;
                }
                Err(error)
            }
        }
    }

    /// Creates a book owned by the actor.
    pub async fn create_book(&self, actor: &UserContext, input: &ContainerInput<'_>) -> DomainResult<Book> {
        let id = self
            .create_container(
                actor,
                EntityType::Book,
                None,
                ContainerWrite::Full(input),
                None,
                None,
            )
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
            .create_container(
                actor,
                EntityType::Chapter,
                Some(book),
                ContainerWrite::Full(input),
                None,
                None,
            )
            .await?;
        self.chapter(id).await?.ok_or(DomainError::NotFound)
    }

    pub(crate) async fn create_container(
        &self,
        actor: &UserContext,
        kind: EntityType,
        book: Option<u64>,
        input: ContainerWrite<'_>,
        books: Option<&[u64]>,
        priority: Option<u32>,
    ) -> DomainResult<u64> {
        let mut tx = self.begin_domain().await?;
        let (id, activity) = self
            .create_container_on(&mut tx, actor, kind, book, input, (books, priority))
            .await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(id)
    }

    pub(crate) async fn create_container_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        kind: EntityType,
        book: Option<u64>,
        input: ContainerWrite<'_>,
        (books, priority): (Option<&[u64]>, Option<u32>),
    ) -> DomainResult<(u64, ActivityEvent)> {
        match (kind, book) {
            (EntityType::Shelf, _) => actor.require(Permission::BookshelfCreateAll)?,
            (EntityType::Book, _) => actor.require(Permission::BookCreateAll)?,
            (EntityType::Chapter, Some(id)) => {
                let parent = self.lock_entity(db, EntityKey::new(id, EntityType::Book)).await?;
                let access = PermissionApplicator::new(self, actor);
                access.require(db, &parent, Permission::View).await?;
                access.require(db, &parent, Permission::ChapterCreate).await?;
                self.require_mirror_editable(db, parent.key).await?;
            }
            _ => return Err(DomainError::Invalid("invalid container parent")),
        }
        self.insert_container_on(db, actor, (kind, book), input, (books, priority))
            .await
    }

    // The portable import runner has already checked the complete permission matrix
    // under the domain lock. In particular, viewing a newly created book is not
    // a separate prerequisite for importing its chapters.
    pub(crate) async fn insert_container_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        (kind, book): (EntityType, Option<u64>),
        input: ContainerWrite<'_>,
        (books, priority): (Option<&[u64]>, Option<u32>),
    ) -> DomainResult<(u64, ActivityEvent)> {
        if books.is_some() && kind != EntityType::Shelf {
            return Err(DomainError::Invalid("only shelves support book memberships"));
        }
        let name = input.name().unwrap_or_default();
        validate_name(name)?;
        let priority = match (kind, book) {
            (EntityType::Shelf | EntityType::Book, _) => None,
            (EntityType::Chapter, Some(id)) => Some(match priority {
                Some(priority) => priority,
                None => self.next_priority(db, id, None).await?,
            }),
            _ => return Err(DomainError::Invalid("invalid container parent")),
        };
        let slug = SlugGenerator(self)
            .entity_slug(db, kind, book, name, None)
            .await?;
        let id = self
            .entity_insert(
                db,
                "type,name,slug,book_id,priority,created_by,updated_by,owned_by,created_at,updated_at",
                "?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP",
            )
            .await?
            .bind(kind.as_str())
            .bind(name.trim())
            .bind(slug)
            .bind(book)
            .bind(priority)
            .bind(actor.id())
            .bind(actor.id())
            .bind(actor.id())
            .insert_id(&mut *db)
            .await?;
        let key = EntityKey::new(id, kind);
        self.store_container(db, actor, key, &input, false).await?;
        if kind == EntityType::Book
            && !matches!(&input, ContainerWrite::Full(input) if input.sort_rule_id.is_some())
        {
            crate::sorting::SortRules::new(self)
                .assign_default_on(db, id)
                .await?;
        }
        JointPermissionBuilder(self).rebuild(db, Some(key), None).await?;
        let activity = self
            .record_activity(db, actor.id(), event(kind, true), key, "")
            .await?;
        if let Some(books) = books {
            self.edit_memberships_on(db, actor, id, books, false).await?;
        }
        self.emit_entity_event(db, EntityEvent::Created(key)).await?;
        self.save_entity_tags(db, key, input.tags()).await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(db, book, &[key])
            .await?;
        Ok((id, activity))
    }

    /// Updates a shelf or book and its cover image in one transaction, cleaning superseded files post-commit.
    pub async fn update_container_with_cover(
        &self,
        actor: &UserContext,
        disks: &crate::media::MediaStorage,
        key: EntityKey,
        input: &ContainerInput<'_>,
        books: Option<&[u64]>,
        cover: FieldUpdate<Option<crate::media::PreparedCover>>,
    ) -> DomainResult<Entity> {
        if !matches!(key.kind, EntityType::Book | EntityType::Shelf) {
            return Err(DomainError::Invalid(
                "only books and shelves support cover images",
            ));
        }
        if books.is_some() && key.kind != EntityType::Shelf {
            return Err(DomainError::Invalid("only shelves support book memberships"));
        }
        if matches!(cover, FieldUpdate::Set(_)) && input.image_id.is_some() {
            return Err(DomainError::Invalid(
                "cannot specify both image_id and a cover update",
            ));
        }
        let images = crate::media::ImageService::new(self, disks);
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<(Entity, Option<u32>)> = async {
            let mut tx = self.begin_domain().await?;
            let (row, activities) = self
                .update_container_on(
                    &mut tx,
                    actor,
                    key,
                    ContainerWrite::Full(input),
                    books,
                    (None, None),
                )
                .await?;
            let old = match cover {
                FieldUpdate::Keep => None,
                FieldUpdate::Set(cover) => {
                    images
                        .change_cover_on(&mut tx, actor, key, cover, &mut created)
                        .await?
                }
            };
            commit_attempted = true;
            self.commit_with_activities(tx, &activities).await?;
            Ok((row, old))
        }
        .await;
        match result {
            Ok((row, old)) => {
                if let Some(old) = old
                    && let Err(error) = images.cleanup_replaced_cover(key, old).await
                {
                    log::warn!("Failed to clean up replaced cover {old}: {error}");
                }
                Ok(row)
            }
            Err(error) => {
                if commit_attempted {
                    images.clean_created_after_uncertain_commit(&created).await;
                } else {
                    images.clean_created(&created).await;
                }
                Err(error)
            }
        }
    }

    /// Replaces editable shelf, book or chapter fields and records previous URLs on rename.
    pub async fn update_container(
        &self,
        actor: &UserContext,
        key: EntityKey,
        input: &ContainerInput<'_>,
    ) -> DomainResult<Entity> {
        self.update_container_inner(actor, key, ContainerWrite::Full(input), None, None, None)
            .await
    }

    /// Updates shelf metadata and, when supplied, its ordered membership in one transaction.
    ///
    /// ```no_run
    /// # async fn rename(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let input = oxshelf_core::entities::ContainerInput { name: "Renamed", ..Default::default() };
    /// repo.update_shelf(actor, 10, &input, Some(&[1, 2])).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_shelf(
        &self,
        actor: &UserContext,
        id: u64,
        input: &ContainerInput<'_>,
        books: Option<&[u64]>,
    ) -> DomainResult<Entity> {
        self.update_container_inner(
            actor,
            EntityKey::new(id, EntityType::Shelf),
            ContainerWrite::Full(input),
            books,
            None,
            None,
        )
        .await
    }

    pub(crate) async fn update_container_inner(
        &self,
        actor: &UserContext,
        key: EntityKey,
        input: ContainerWrite<'_>,
        books: Option<&[u64]>,
        destination: Option<u64>,
        priority: Option<u32>,
    ) -> DomainResult<Entity> {
        let mut tx = self.begin_domain().await?;
        let (row, activities) = self
            .update_container_on(&mut tx, actor, key, input, books, (destination, priority))
            .await?;
        self.commit_with_activities(tx, &activities).await?;
        Ok(row)
    }

    pub(crate) async fn update_container_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        key: EntityKey,
        input: ContainerWrite<'_>,
        books: Option<&[u64]>,
        (destination, priority): (Option<u64>, Option<u32>),
    ) -> DomainResult<(Entity, Vec<ActivityEvent>)> {
        if key.kind == EntityType::Page {
            return Err(DomainError::Invalid("expected a container"));
        }
        if books.is_some() && key.kind != EntityType::Shelf {
            return Err(DomainError::Invalid("only shelves support book memberships"));
        }
        let previous = self.lock_entity(db, key).await?;
        let mut activities = Vec::new();
        let mut row = previous.clone();
        let access = PermissionApplicator::new(self, actor);
        access.require(db, &row, Permission::View).await?;
        access.require(db, &row, Permission::Update).await?;
        if let Some(book) = destination.filter(|book| row.book_id != Some(*book)) {
            access.require(db, &row, Permission::Delete).await?;
            let destination = self
                .lock_entity(db, EntityKey::new(book, EntityType::Book))
                .await
                .map_err(|error| match error {
                    DomainError::NotFound => DomainError::Invalid("The selected book was not found"),
                    _ => error,
                })?;
            if !access.check_on(db, &destination, Permission::View).await? {
                return Err(DomainError::Invalid("The selected book was not found"));
            }
            let (moved, activity) =
                self.move_entity_on(db, actor, key, book, None)
                    .await
                    .map_err(|error| {
                        if matches!(error, DomainError::NotFound) {
                            DomainError::Invalid("The selected book was not found")
                        } else {
                            error
                        }
                    })?;
            row = moved;
            activities.extend(activity);
        }
        if key.kind == EntityType::Chapter
            || matches!(&input, ContainerWrite::Full(input) if key.kind == EntityType::Book && input.sort_rule_id.is_some())
        {
            self.require_mirror_editable(db, key).await?;
        }
        if let Some(name) = input.name() {
            self.rename(db, &mut row, name).await?;
        }
        self.store_container(db, actor, key, &input, true).await?;
        let table = self.table("entities");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,slug=?,priority=COALESCE(?,priority),updated_by=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=?"
        )))
        .bind(&row.name)
        .bind(&row.slug)
        .bind(priority)
        .bind(actor.id())
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *db)
        .await?;
        activities.push(
            self.record_activity(db, actor.id(), event(key.kind, false), key, "")
                .await?,
        );
        if let Some(books) = books {
            self.edit_memberships_on(db, actor, key.id, books, false).await?;
        }
        let row = self.lock_entity(db, key).await?;
        self.emit_entity_event(db, EntityEvent::Updated(&previous))
            .await?;
        self.save_entity_tags(db, key, input.tags()).await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(db, row.book_id, &[key])
            .await?;
        let row = self.lock_entity(db, key).await?;
        Ok((row, activities))
    }

    pub(crate) async fn store_container(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        key: EntityKey,
        input: &ContainerWrite<'_>,
        update: bool,
    ) -> DomainResult<()> {
        let data = self.table("entity_container_data");
        let (description, template, image, sort, api) = match input {
            ContainerWrite::Full(input) => (
                Some(input.description_html),
                &input.default_template_id,
                input.image_id,
                input.sort_rule_id,
                false,
            ),
            ContainerWrite::Api(input) => (
                input.description_html,
                &input.default_template_id,
                None,
                None,
                true,
            ),
        };
        let stored: Option<crate::models::ContainerData> = if update && api {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {data} WHERE entity_id=? AND entity_type=? FOR UPDATE"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_optional(&mut *db)
            .await?
        } else {
            None
        };
        let (mut text, html) = match description {
            Some(html) => self.content.prepare(html)?,
            None => stored
                .as_ref()
                .map(|row| (row.description.clone(), row.description_html.clone()))
                .unwrap_or_default(),
        };
        if let ContainerWrite::Api(input) = input
            && let Some(description) = input.description
        {
            text = description.to_owned();
        }
        let (template, replace_template) = match *template {
            FieldUpdate::Keep => (None, false),
            FieldUpdate::Set(id) if api && id == stored.as_ref().and_then(|row| row.default_template_id) => {
                (None, false)
            }
            FieldUpdate::Set(Some(id)) => {
                let visible = self.visible_template_id(db, actor, id).await?;
                if !api && visible.is_none() {
                    return Err(DomainError::Invalid(
                        "default template must be a published template",
                    ));
                }
                (visible, true)
            }
            FieldUpdate::Set(None) => (None, true),
        };
        let conflict = if db.kind().mysql_family() {
            "ON DUPLICATE KEY UPDATE description=VALUES(description),description_html=VALUES(description_html),default_template_id=CASE WHEN ? THEN VALUES(default_template_id) ELSE default_template_id END,image_id=COALESCE(VALUES(image_id),image_id),sort_rule_id=COALESCE(VALUES(sort_rule_id),sort_rule_id)".to_owned()
        } else {
            format!(
                "ON CONFLICT (entity_id,entity_type) DO UPDATE SET description=excluded.description,description_html=excluded.description_html,default_template_id=CASE WHEN ? THEN excluded.default_template_id ELSE {data}.default_template_id END,image_id=COALESCE(excluded.image_id,{data}.image_id),sort_rule_id=COALESCE(excluded.sort_rule_id,{data}.sort_rule_id)"
            )
        };
        crate::db::query(AssertSqlSafe(format!("INSERT INTO {data} (entity_id,entity_type,description,description_html,default_template_id,image_id,sort_rule_id) VALUES (?,?,?,?,?,?,?) {conflict}")))
            .bind(key.id).bind(key.kind.as_str()).bind(text).bind(html).bind(template).bind(image).bind(sort).bind(replace_template)
            .execute(&mut *db).await?;
        Ok(())
    }

    async fn visible_template_id(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
    ) -> DomainResult<Option<u64>> {
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut query = QueryBuilder::new(format!(
            "SELECT e.id FROM {entities} e JOIN {pages} p ON p.page_id=e.id
             WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND p.template=TRUE AND e.id="
        ));
        query.push_bind(id);
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut query);
        Ok(query.build_query_scalar().fetch_optional(&mut *db).await?)
    }

    async fn copied_template_id(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        source: EntityKey,
    ) -> DomainResult<Option<u64>> {
        let data = self.table("entity_container_data");
        let id = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT default_template_id FROM {data} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(source.id)
        .bind(source.kind.as_str())
        .fetch_optional(&mut *db)
        .await?
        .flatten();
        match id {
            Some(id) => self.visible_template_id(db, actor, id).await,
            None => Ok(None),
        }
    }

    pub(crate) async fn rename(&self, db: &mut DbConn, entity: &mut Entity, name: &str) -> DomainResult<()> {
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
        let mut tx = self.begin_domain().await?;
        let (result, activity) = self.move_entity_on(&mut tx, actor, key, book, chapter).await?;
        self.commit_with_activities(tx, activity.iter()).await?;
        Ok(result)
    }

    pub(crate) async fn move_entity_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        key: EntityKey,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<(Entity, Option<ActivityEvent>)> {
        let source = self.lock_entity(db, key).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(db, &source, Permission::View).await?;
        access.require(db, &source, Permission::Update).await?;
        access.require(db, &source, Permission::Delete).await?;
        if key.kind == EntityType::Page {
            self.require_draft_owner(db, actor, &source).await?;
            self.require_page_hierarchy_on(db, actor, key.id).await?;
        }
        let parent = self.lock_parent(db, book, chapter).await?;
        access.require(db, &parent, Permission::View).await?;
        access
            .require(
                db,
                &parent,
                if key.kind == EntityType::Page {
                    Permission::PageCreate
                } else {
                    Permission::ChapterCreate
                },
            )
            .await?;
        if (source.book_id, source.chapter_id.filter(|id| *id != 0)) == (Some(book), chapter)
            && (key.kind != EntityType::Page || self.page_parent_on(db, key.id).await?.is_none())
        {
            self.require_mirror_editable(db, key).await?;
            self.require_mirror_destination(db, book, parent.key).await?;
            return Ok((source, None));
        }
        let moved_children = if key.kind == EntityType::Page {
            self.prepare_page_subtree_move(db, actor, &source, book).await?
        } else if source.book_id != Some(book) {
            self.authorized_chapter_move_pages(db, actor, key.id, &parent)
                .await?
                .ok_or(DomainError::Forbidden)?
        } else {
            Vec::new()
        };
        self.require_mirror_editable(db, key).await?;
        self.require_mirror_destination(db, book, parent.key).await?;
        let destination_chapter = if key.kind == EntityType::Chapter {
            Some(key.id)
        } else {
            chapter
        };
        self.move_row(db, actor, &source, book, chapter, source.priority)
            .await?;
        for page in &moved_children {
            self.move_row(db, actor, page, book, destination_chapter, page.priority)
                .await?;
        }
        let builder = JointPermissionBuilder(self);
        builder.rebuild(db, Some(key), None).await?;
        if key.kind == EntityType::Page {
            for page in &moved_children {
                builder.rebuild(db, Some(page.key), None).await?;
            }
        }
        let activity = self
            .record_activity(
                db,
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
        self.emit_entity_event(db, EntityEvent::Moved(&source)).await?;
        for page in &moved_children {
            self.emit_entity_event(db, EntityEvent::Moved(page)).await?;
        }
        let mut moved_keys = Vec::with_capacity(1 + moved_children.len());
        moved_keys.push(key);
        moved_keys.extend(moved_children.iter().map(|page| page.key));
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(db, Some(book), &moved_keys)
            .await?;
        Ok((self.lock_entity(db, key).await?, Some(activity)))
    }

    pub(crate) async fn prepare_page_subtree_move(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        source: &Entity,
        destination_book: u64,
    ) -> DomainResult<Vec<Entity>> {
        let pages = self.page_descendants_on(db, source.key.id).await?;
        let parent = self.page_parent_on(db, source.key.id).await?;
        if parent.is_some() || !pages.is_empty() {
            let book = self
                .lock_entity(db, EntityKey::new(destination_book, EntityType::Book))
                .await?;
            PermissionApplicator::new(self, actor)
                .require(db, &book, Permission::View)
                .await?;
            self.require_graph_page_on(db, actor, source.key.id).await?;
            if !self.can_reparent_all(db, actor, &pages).await? {
                return Err(DomainError::Forbidden);
            }
            // Detaching can only reduce the depth of this subtree.
            self.reparent_page_on(db, source.key.id, None).await?;
        }
        Ok(pages)
    }

    pub(crate) async fn authorized_chapter_move_pages(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        chapter: u64,
        destination_book: &Entity,
    ) -> DomainResult<Option<Vec<Entity>>> {
        let pages = self.lock_chapter_pages(db, chapter).await?;
        let access = PermissionApplicator::new(self, actor);
        if (!pages.is_empty()
            && !access
                .check_on(db, destination_book, Permission::PageCreate)
                .await?)
            || !self.can_reparent_all(db, actor, &pages).await?
        {
            return Ok(None);
        }
        Ok(Some(pages))
    }

    async fn lock_chapter_pages(&self, db: &mut DbConn, chapter: u64) -> DomainResult<Vec<Entity>> {
        let table = self.table("entities");
        // Even drafts and trashed rows have their book changed by a chapter move.
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE chapter_id=? AND type='page' ORDER BY id FOR UPDATE"
        )))
        .bind(chapter)
        .fetch_all(&mut *db)
        .await?)
    }

    pub(crate) async fn can_reparent_all(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        rows: &[Entity],
    ) -> DomainResult<bool> {
        let access = PermissionApplicator::new(self, actor);
        for row in rows {
            if row.key.kind == EntityType::Page && row.deleted_at.is_none() {
                self.require_page_hierarchy_on(db, actor, row.key.id).await?;
            }
            // View also enforces ownership of drafts, even for an administrator.
            for action in [Permission::View, Permission::Update, Permission::Delete] {
                if !access.check_on(db, row, action).await? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Copies a published page, chapter, or book, along with visible published descendants.
    ///
    /// The new entities inherit destination permissions. Links between copies are
    /// remapped in the same transaction, using the supplied app URL configuration.
    ///
    /// ```no_run
    /// # async fn copy(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, source: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::{entities::CopyInput, references::ReferenceUpdater};
    /// let input = CopyInput { name: "Handbook copy", book_id: None, chapter_id: None };
    /// repo.copy_entity(actor, source, &input, &ReferenceUpdater::default()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn copy_entity(
        &self,
        actor: &UserContext,
        key: EntityKey,
        input: &CopyInput<'_>,
        references: &ReferenceUpdater,
    ) -> DomainResult<Entity> {
        validate_name(input.name)?;
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut tx = self.begin_domain_transaction().await?;
        let db = tx.conn();
        let source = self.lock_entity(db, key).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(db, &source, Permission::View).await?;
        if key.kind == EntityType::Page {
            self.require_page_hierarchy_on(db, actor, key.id).await?;
        }
        if let Some(book) = source.book_id {
            let book = self
                .lock_entity(db, EntityKey::new(book, EntityType::Book))
                .await?;
            access.require(db, &book, Permission::View).await?;
        }
        let priority = match (key.kind, input.book_id, input.chapter_id) {
            (EntityType::Book, None, None) => {
                actor.require(Permission::BookCreateAll)?;
                None
            }
            (EntityType::Chapter, Some(book), None) | (EntityType::Page, Some(book), _) => {
                let book_row = self
                    .lock_entity(db, EntityKey::new(book, EntityType::Book))
                    .await?;
                access.require(db, &book_row, Permission::View).await?;
                let parent = self.lock_parent(db, book, input.chapter_id).await?;
                access.require(db, &parent, Permission::View).await?;
                let permission = if key.kind == EntityType::Page {
                    Permission::PageCreate
                } else {
                    Permission::ChapterCreate
                };
                access.require(db, &parent, permission).await?;
                self.require_mirror_destination(db, book, parent.key).await?;
                Some(self.next_priority(db, book, input.chapter_id).await?)
            }
            _ => return Err(DomainError::Invalid("invalid copy destination")),
        };
        let request = CopyRow {
            name: input.name,
            book: input.book_id,
            chapter: input.chapter_id,
            priority,
        };
        // Read descendants before adding anything (the copy may be in the same book).
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let mut descendants = QueryBuilder::new(format!(
            "SELECT e.* FROM {entities} e LEFT JOIN {pages} p ON e.type='page' AND p.page_id=e.id
             WHERE e.deleted_at IS NULL AND (e.type='chapter' OR (e.type='page' AND p.draft=FALSE))"
        ));
        let children: Vec<Entity> = match key.kind {
            EntityType::Page | EntityType::Shelf => Vec::new(),
            kind => {
                descendants
                    .push(" AND e.book_id=")
                    .push_bind(if kind == EntityType::Book {
                        key.id
                    } else {
                        source.book_id.ok_or(DomainError::NotFound)?
                    });
                if kind == EntityType::Chapter {
                    descendants
                        .push(" AND e.type='page' AND e.chapter_id=")
                        .push_bind(key.id);
                }
                access.restrict_entity_sql(&mut descendants);
                descendants
                    .push(" ORDER BY e.type,e.priority")
                    .push(self.kind().asc())
                    .push(",e.id");
                descendants.build_query_as().fetch_all(&mut *db).await?
            }
        };
        let root = self.insert_copy(db, actor, key, request).await?;
        let root_row = self.lock_entity(db, root).await?;
        let mut copies = vec![(key, root)];
        let mut chapters = HashMap::new();
        let allows_book_chapters =
            key.kind == EntityType::Book && access.check_on(db, &root_row, Permission::ChapterCreate).await?;
        let allows_book_pages =
            key.kind == EntityType::Book && access.check_on(db, &root_row, Permission::PageCreate).await?;
        if key.kind == EntityType::Chapter && access.check_on(db, &root_row, Permission::PageCreate).await? {
            chapters.insert(key.id, root.id);
        }
        let book = if key.kind == EntityType::Book {
            Some(root.id)
        } else {
            input.book_id
        };
        for child in children {
            let chapter = match (child.key.kind, child.chapter_id.filter(|id| *id != 0)) {
                (EntityType::Chapter, _) if allows_book_chapters => None,
                (EntityType::Page, Some(id)) => {
                    let Some(&copy) = chapters.get(&id) else { continue };
                    Some(copy)
                }
                (EntityType::Page, None) if allows_book_pages => None,
                _ => continue,
            };
            let new = self
                .insert_copy(
                    db,
                    actor,
                    child.key,
                    CopyRow {
                        name: &child.name,
                        book,
                        chapter,
                        priority: child.priority,
                    },
                )
                .await?;
            if child.key.kind == EntityType::Chapter {
                let copied_chapter = self.lock_entity(db, new).await?;
                if access
                    .check_on(db, &copied_chapter, Permission::PageCreate)
                    .await?
                {
                    chapters.insert(child.key.id, new.id);
                }
            }
            copies.push((child.key, new));
        }
        // Parents have already been inserted. Rebuild permissions and then
        // maintain the derived indexes only after the links point at the copies.
        for &(_, copy) in &copies {
            JointPermissionBuilder(self).rebuild(db, Some(copy), None).await?;
        }
        if key.kind == EntityType::Book {
            let membership = self.table("bookshelves_books");
            let shelves: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT e.* FROM {entities} e JOIN {membership} m ON m.bookshelf_id=e.id
                 WHERE e.type='bookshelf' AND e.deleted_at IS NULL AND m.book_id=? ORDER BY e.id FOR UPDATE"
            )))
            .bind(key.id)
            .fetch_all(&mut *db)
            .await?;
            for shelf in shelves {
                if access.check_on(db, &shelf, Permission::View).await?
                    && access.check_on(db, &shelf, Permission::Update).await?
                    && access.check_on(db, &root_row, Permission::View).await?
                {
                    self.edit_memberships_on(db, actor, shelf.key.id, &[root.id], true)
                        .await?;
                }
            }
        }
        let activity = self
            .record_activity(db, actor.id(), event(key.kind, true), root, "")
            .await?;
        references.remap_copy(&mut tx, &copies).await?;
        for (_, copy) in copies {
            self.emit_entity_event(tx.conn(), EntityEvent::Created(copy))
                .await?;
        }
        tx.commit_with_activities([&activity]).await?;
        Ok(root_row)
    }

    async fn insert_copy(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        source: EntityKey,
        input: CopyRow<'_>,
    ) -> DomainResult<EntityKey> {
        let slug = SlugGenerator(self)
            .entity_slug(db, source.kind, input.book, input.name, None)
            .await?;
        let id = self.entity_insert(db, "type,name,slug,book_id,chapter_id,priority,created_by,updated_by,owned_by,created_at,updated_at", "?,?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP").await?.bind(source.kind.as_str()).bind(input.name.trim()).bind(slug)
            .bind(input.book).bind(input.chapter).bind(input.priority)
            .bind(actor.id()).bind(actor.id()).bind(actor.id())
            .insert_id(&mut *db).await?;
        let inserted = if source.kind == EntityType::Page {
            let pages = self.table("entity_page_data");
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {pages} (page_id,draft,template,revision_count,editor,html,text,markdown)
                 SELECT ?,false,template AND ?,1,editor,html,text,markdown FROM {pages} WHERE page_id=? AND draft=FALSE"
            )))
            .bind(id)
            .bind(actor.has(Permission::TemplatesManage))
            .bind(source.id)
            .execute(&mut *db)
            .await?
        } else {
            let data = self.table("entity_container_data");
            let template = self.copied_template_id(db, actor, source).await?;
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {data} (entity_id,entity_type,description,description_html,image_id,sort_rule_id,default_template_id)
                 SELECT ?,entity_type,description,description_html,image_id,sort_rule_id,? FROM {data} WHERE entity_id=? AND entity_type=?"
            ))).bind(id).bind(template).bind(source.id).bind(source.kind.as_str()).execute(&mut *db).await?
        };
        if inserted.rows_affected() != 1 {
            return Err(DomainError::NotFound);
        }
        if source.kind == EntityType::Page {
            let source_page = self.page_on(db, source.id).await?;
            let source_canonical = self.canonical_doc_on(db, &source_page).await?;
            let page = self.page_on(db, id).await?;
            let rev_id = self
                .insert_revision(db, actor.id(), &page, "version", Some("Initial publish"))
                .await?;
            if let Some(doc) = source_canonical.as_ref() {
                self.write_canonical_doc(db, &page, doc).await?;
                self.write_revision_doc(db, rev_id, doc, 0).await?;
            }
        }
        let tags = self.table("tags");
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {tags} (entity_id,entity_type,name,value,\"order\")
             SELECT ?,entity_type,name,value,\"order\" FROM {tags} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(id)
        .bind(source.id)
        .bind(source.kind.as_str())
        .execute(&mut *db)
        .await?;
        Ok(EntityKey::new(id, source.kind))
    }

    pub(crate) async fn move_row(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        row: &Entity,
        book: u64,
        chapter: Option<u64>,
        priority: Option<u32>,
    ) -> DomainResult<()> {
        let table = self.table("entities");
        let slug = if row.book_id == Some(book) || row.slug.is_empty() {
            row.slug.clone()
        } else {
            SlugHistory(self).record(db, row).await?;
            SlugGenerator(self)
                .entity_slug(db, row.key.kind, Some(book), &row.name, Some(row.key.id))
                .await?
        };
        crate::db::query(AssertSqlSafe(format!("UPDATE {table} SET book_id=?,chapter_id=?,slug=?,priority=?,updated_by=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=?")))
            .bind(book).bind(chapter).bind(slug).bind(priority).bind(actor.id()).bind(row.key.id).bind(row.key.kind.as_str()).execute(&mut *db).await?;
        Ok(())
    }

    pub(crate) async fn lock_parent(
        &self,
        db: &mut DbConn,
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
        db: &mut DbConn,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<u32> {
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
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
        let max: Option<u32> = q.build_query_scalar().fetch_one(&mut *db).await?;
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
        let mut tx = self.begin_domain().await?;
        let row = self
            .lock_entity(&mut tx, EntityKey::new(shelf, EntityType::Shelf))
            .await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &row, Permission::View).await?;
        access.require(&mut tx, &row, Permission::Update).await?;
        self.edit_memberships_on(&mut tx, actor, shelf, books, append)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn edit_memberships_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        shelf: u64,
        books: &[u64],
        append: bool,
    ) -> DomainResult<()> {
        let access = PermissionApplicator::new(self, actor);
        let membership = self.table("bookshelves_books");
        let entities = self.table("entities");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.id FROM {membership} m JOIN {entities} e ON e.id=m.book_id WHERE e.type="
        ));
        q.push_bind("book")
            .push(" AND m.bookshelf_id=")
            .push_bind(shelf)
            .push(" AND e.deleted_at IS NULL");
        access.restrict_entity_sql(&mut q);
        q.push(" ORDER BY m.\"order\",m.book_id");
        let visible: Vec<u64> = q.build_query_scalar().fetch_all(&mut *db).await?;
        let mut seen = HashSet::new();
        let books: Vec<_> = books.iter().copied().filter(|id| seen.insert(*id)).collect();
        if !append {
            for id in visible {
                crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {membership} WHERE bookshelf_id=? AND book_id=?"
                )))
                .bind(shelf)
                .bind(id)
                .execute(&mut *db)
                .await?;
            }
        }
        let mut order = 0u32;
        let hidden: Vec<u64> = if append {
            let max: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT MAX(\"order\") FROM {membership} WHERE bookshelf_id=?"
            )))
            .bind(shelf)
            .fetch_one(&mut *db)
            .await?;
            order = max.map_or(0, |n| n.saturating_add(1));
            Vec::new()
        } else {
            crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT book_id FROM {membership} WHERE bookshelf_id=? ORDER BY \"order\",book_id"
            )))
            .bind(shelf)
            .fetch_all(&mut *db)
            .await?
        };
        for id in books {
            let book = self.lock_entity(db, EntityKey::new(id, EntityType::Book)).await?;
            access.require(db, &book, Permission::View).await?;
            let conflict = if db.kind().mysql_family() {
                "ON DUPLICATE KEY UPDATE book_id=VALUES(book_id)"
            } else {
                "ON CONFLICT (bookshelf_id,book_id) DO NOTHING"
            };
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {membership} (bookshelf_id,book_id,\"order\") VALUES (?,?,?) {conflict}"
            )))
            .bind(shelf)
            .bind(id)
            .bind(order)
            .execute(&mut *db)
            .await?;
            order = order.saturating_add(1);
        }
        for id in hidden {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {membership} SET \"order\"=? WHERE bookshelf_id=? AND book_id=?"
            )))
            .bind(order)
            .bind(shelf)
            .bind(id)
            .execute(&mut *db)
            .await?;
            order = order.saturating_add(1);
        }
        Ok(())
    }

    /// Lists ordered shelf members as metadata and bounded plain-text excerpts.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let books = repo.shelf_books_meta(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn shelf_books_meta(&self, actor: &UserContext, shelf: u64) -> DomainResult<Vec<EntityMeta>> {
        if self
            .visible_entity(actor, EntityKey::new(shelf, EntityType::Shelf))
            .await?
            .is_none()
        {
            return Err(DomainError::NotFound);
        }
        let membership = self.table("bookshelves_books");
        let entities = self.table("entities");
        let containers = self.table("entity_container_data");
        let mut query = QueryBuilder::new(format!(
            "SELECT e.*,NULL AS book_slug,FALSE AS draft,SUBSTRING(c.description,1,140) AS excerpt FROM {membership} m JOIN {entities} e ON e.id=m.book_id AND e.type='book' JOIN {containers} c ON c.entity_id=e.id AND c.entity_type=e.type WHERE e.deleted_at IS NULL AND m.bookshelf_id="
        ));
        query.push_bind(shelf);
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut query);
        query.push(" ORDER BY m.\"order\",m.book_id");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Returns visible book IDs that belong to at least one visible bookshelf in `shelf_ids`.
    pub async fn visible_shelved_book_ids(
        &self,
        actor: &UserContext,
        shelf_ids: &[u64],
    ) -> DomainResult<std::collections::BTreeSet<u64>> {
        let unique_ids: Vec<u64> = shelf_ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique_ids.is_empty() {
            return Ok(std::collections::BTreeSet::new());
        }
        let membership = self.table("bookshelves_books");
        let entities = self.table("entities");
        let perms = PermissionApplicator::new(self, actor);
        let mut out = std::collections::BTreeSet::new();
        for chunk in unique_ids.chunks(500) {
            let mut query = QueryBuilder::new(format!(
                "SELECT DISTINCT m.book_id FROM {membership} m JOIN {entities} s ON s.id=m.bookshelf_id AND s.type='bookshelf' AND s.deleted_at IS NULL JOIN {entities} e ON e.id=m.book_id AND e.type='book' AND e.deleted_at IS NULL WHERE m.bookshelf_id IN ("
            ));
            let mut sep = query.separated(",");
            for id in chunk {
                sep.push_bind(*id);
            }
            sep.push_unseparated(")");
            perms.restrict_shelf_sql(&mut query);
            perms.restrict_entity_sql(&mut query);
            let ids: Vec<u64> = query.build_query_scalar().fetch_all(&self.pool).await?;
            out.extend(ids);
        }
        Ok(out)
    }

    /// Returns ordered visible book IDs grouped by visible shelf ID for the supplied shelf IDs.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let links = repo.visible_shelf_book_links(actor, &[1, 2]).await?;
    /// # let _ = links;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_shelf_book_links(
        &self,
        actor: &UserContext,
        shelf_ids: &[u64],
    ) -> DomainResult<std::collections::HashMap<u64, Vec<u64>>> {
        let mut out: std::collections::HashMap<u64, Vec<u64>> = std::collections::HashMap::new();
        let unique_ids: Vec<u64> = shelf_ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique_ids.is_empty() {
            return Ok(out);
        }
        let membership = self.table("bookshelves_books");
        let entities = self.table("entities");
        let perms = PermissionApplicator::new(self, actor);
        for chunk in unique_ids.chunks(500) {
            let mut query = QueryBuilder::new(format!(
                "SELECT m.bookshelf_id, m.book_id FROM {membership} m JOIN {entities} s ON s.id=m.bookshelf_id AND s.type='bookshelf' AND s.deleted_at IS NULL JOIN {entities} e ON e.id=m.book_id AND e.type='book' AND e.deleted_at IS NULL WHERE m.bookshelf_id IN ("
            ));
            let mut sep = query.separated(",");
            for id in chunk {
                sep.push_bind(*id);
            }
            sep.push_unseparated(")");
            perms.restrict_shelf_sql(&mut query);
            perms.restrict_entity_sql(&mut query);
            query.push(" ORDER BY m.bookshelf_id ASC, m.\"order\" ASC, m.book_id ASC");
            let rows: Vec<(u64, u64)> = query.build_query_as().fetch_all(&self.pool).await?;
            for (shelf_id, book_id) in rows {
                out.entry(shelf_id).or_default().push(book_id);
            }
        }
        Ok(out)
    }

    /// Counts visible published pages for each supplied book ID in batched queries, enforcing
    /// both page and parent-book navigation permissions.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let counts = repo.visible_book_published_page_counts(actor, &[1, 2]).await?;
    /// # let _ = counts;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn visible_book_published_page_counts(
        &self,
        actor: &UserContext,
        book_ids: &[u64],
    ) -> DomainResult<std::collections::HashMap<u64, usize>> {
        let mut out: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
        let unique_ids: Vec<u64> = book_ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique_ids.is_empty() {
            return Ok(out);
        }
        let entities = self.table("entities");
        let pages = self.table("entity_page_data");
        let perms = PermissionApplicator::new(self, actor);
        for chunk in unique_ids.chunks(500) {
            let mut query = QueryBuilder::new(format!(
                "SELECT e.book_id, COUNT(*) AS cnt FROM {entities} e JOIN {pages} p ON p.page_id=e.id LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND e.book_id IN ("
            ));
            let mut sep = query.separated(",");
            for id in chunk {
                sep.push_bind(*id);
            }
            sep.push_unseparated(")");
            perms.restrict_navigation_sql(&mut query);
            query.push(" GROUP BY e.book_id");
            let rows: Vec<(u64, u64)> = query.build_query_as().fetch_all(&self.pool).await?;
            for (book_id, count) in rows {
                out.insert(book_id, usize::try_from(count).unwrap_or(usize::MAX));
            }
        }
        Ok(out)
    }

    /// Lists the visible books in shelf order.
    pub async fn shelf_books(&self, actor: &UserContext, shelf: u64) -> DomainResult<Vec<Book>> {
        let membership = self.table("bookshelves_books");
        let e = self.table("entities");
        let c = self.table("entity_container_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.*,c.* FROM {membership} m JOIN {e} e ON e.id=m.book_id JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type WHERE e.type="
        ));
        q.push_bind("book")
            .push(" AND e.deleted_at IS NULL AND m.bookshelf_id=")
            .push_bind(shelf);
        if self.visible_shelf(actor, shelf).await?.is_none() {
            return Err(DomainError::NotFound);
        }
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut q);
        q.push(" ORDER BY m.\"order\",m.book_id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Lists visible chapters and pages, grouping pages under visible chapters.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let tree = repo.book_contents(actor, 1, false).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn book_contents(
        &self,
        actor: &UserContext,
        book: u64,
        show_drafts: bool,
    ) -> DomainResult<BookContents> {
        if self.visible_book(actor, book).await?.is_none() {
            return Err(DomainError::NotFound);
        }
        let e = self.table("entities");
        let c = self.table("entity_container_data");
        let p = self.table("entity_page_data");
        let access = PermissionApplicator::new(self, actor);
        let mut ch = QueryBuilder::new(format!(
            "SELECT e.*,c.* FROM {e} e JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type
             JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL WHERE e.type="
        ));
        ch.push_bind("chapter")
            .push(" AND e.book_id=")
            .push_bind(book)
            .push(" AND e.deleted_at IS NULL");
        access.restrict_navigation_sql(&mut ch);
        ch.push(" ORDER BY e.priority")
            .push(self.kind().asc())
            .push(",e.id");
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

        let mut pages = QueryBuilder::new(format!(
            "SELECT e.*,p.* FROM {e} e JOIN {p} p ON p.page_id=e.id
             JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL WHERE e.type="
        ));
        pages
            .push_bind("page")
            .push(" AND e.book_id=")
            .push_bind(book)
            .push(" AND e.deleted_at IS NULL");
        access.restrict_navigation_sql(&mut pages);
        if show_drafts {
            access.restrict_drafts_sql(&mut pages);
        } else {
            pages.push(" AND p.draft=").push_bind(false);
        }
        pages
            .push(" ORDER BY p.draft DESC,e.priority")
            .push(self.kind().asc())
            .push(",e.id");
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

impl Repository {
    /// Converts a visible, editable and deletable chapter to a standalone book.
    /// Its pages retain their identities, revisions and media in the new book.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let book = repo.convert_chapter_to_book(actor, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn convert_chapter_to_book(&self, actor: &UserContext, chapter: u64) -> DomainResult<Entity> {
        let mut tx = self.begin_domain_transaction().await?;
        let db = tx.conn();
        let chapter = self
            .lock_entity(db, EntityKey::new(chapter, EntityType::Chapter))
            .await?;
        self.require_conversion(db, actor, &chapter).await?;
        let pages = self.lock_conversion_pages(db, actor, &chapter).await?;
        self.require_mirror_editable(db, chapter.key).await?;
        let (book, activity) = self.convert_chapter_on(db, actor, &chapter, &pages, None).await?;
        tx.commit_with_activities([&activity]).await?;
        Ok(book)
    }

    /// Converts a book's chapters into books on a new shelf. Retains the source
    /// book and its slug as a shelf member if it has direct pages.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, storage: &oxshelf_core::media::MediaStorage) -> oxshelf_core::DomainResult<()> {
    /// let shelf = repo.convert_book_to_shelf(actor, 7, storage).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn convert_book_to_shelf(
        &self,
        actor: &UserContext,
        book: u64,
        storage: &MediaStorage,
    ) -> DomainResult<Entity> {
        let mut created_cover_files = Vec::new();
        let mut commit_attempted = false;
        let result = async {
            let mut tx = self.begin_domain_transaction().await?;
            let db = tx.conn();
            let book = self
                .lock_entity(db, EntityKey::new(book, EntityType::Book))
                .await?;
            self.require_conversion(db, actor, &book).await?;
            actor.require(Permission::BookshelfCreateAll)?;
            let entities = self.table("entities");
            let membership = self.table("bookshelves_books");
            let chapters: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {entities} WHERE type='chapter' AND book_id=? ORDER BY priority{},id FOR UPDATE", self.kind().asc()
            )))
            .bind(book.key.id)
            .fetch_all(&mut *db)
            .await?;
            if !self.can_reparent_all(db, actor, &chapters).await? {
                return Err(DomainError::Forbidden);
            }
            let mut plans = Vec::with_capacity(chapters.len());
            for chapter in chapters {
                let pages = self.lock_conversion_pages(db, actor, &chapter).await?;
                plans.push((chapter, pages));
            }

            self.require_mirror_editable(db, book.key).await?;
            let shelf = self
                .insert_conversion_container(db, actor, &book, EntityType::Shelf)
                .await?;
            self.copy_conversion_permissions(db, book.key, shelf.key).await?;
            let mut activities = Vec::new();
            let mut order = 0u32;
            for (chapter, pages) in plans {
                let (child, activity) = self
                    .convert_chapter_on(db, actor, &chapter, &pages, Some(shelf.key))
                    .await?;
                activities.push(activity);
                crate::db::query(AssertSqlSafe(format!(
                    "INSERT INTO {membership} (bookshelf_id,book_id,\"order\") VALUES (?,?,?)"
                )))
                .bind(shelf.key.id)
                .bind(child.key.id)
                .bind(order)
                .execute(&mut *db)
                .await?;
                order = order.saturating_add(1);
            }

            let direct_pages: bool = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT 1 FROM {entities} WHERE type='page' AND book_id=?)"
            )))
            .bind(book.key.id)
            .fetch_one(&mut *db)
            .await?;
            if direct_pages {
                const SUFFIX: &str = " Pages";
                let name = format!(
                    "{}{SUFFIX}",
                    book.name.chars().take(191 - SUFFIX.len()).collect::<String>()
                );
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {entities} SET name=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND type='book'"
                )))
                .bind(name)
                .bind(book.key.id)
                .execute(&mut *db)
                .await?;
                crate::db::query(AssertSqlSafe(format!(
                    "INSERT INTO {membership} (bookshelf_id,book_id,\"order\") VALUES (?,?,?)"
                )))
                .bind(shelf.key.id)
                .bind(book.key.id)
                .bind(order.saturating_add(1))
                .execute(&mut *db)
                .await?;
                self.emit_entity_event(db, EntityEvent::Updated(&book)).await?;
                created_cover_files = ImageService::new(self, storage)
                    .copy_conversion_cover(db, actor, book.key.id, shelf.key.id)
                    .await?;
            } else {
                let transferred = self
                    .transfer_conversion_cover(db, book.key.id, shelf.key.id)
                    .await?;
                if !transferred {
                    created_cover_files = ImageService::new(self, storage)
                        .copy_conversion_cover(db, actor, book.key.id, shelf.key.id)
                        .await?;
                }
                self.remove_converted_source(db, &book).await?;
            }
            JointPermissionBuilder(self)
                .rebuild(db, Some(shelf.key), None)
                .await?;
            activities.push(
                self.record_activity(db, actor.id(), "bookshelf_create_from_book", shelf.key, "")
                    .await?,
            );
            self.emit_entity_event(db, EntityEvent::Created(shelf.key))
                .await?;
            commit_attempted = true;
            tx.commit_with_activities(&activities).await?;
            Ok(shelf)
        }
        .await;
        if result.is_err() && !created_cover_files.is_empty() {
            let images = ImageService::new(self, storage);
            if commit_attempted {
                images
                    .clean_created_after_uncertain_commit(&created_cover_files)
                    .await;
            } else {
                images.clean_created(&created_cover_files).await;
            }
        }
        result
    }

    async fn transfer_conversion_cover(&self, db: &mut DbConn, book: u64, shelf: u64) -> DomainResult<bool> {
        let containers = self.table("entity_container_data");
        let images = self.table("images");
        // Existing copies may share the image row. Transfer only if nothing
        // besides the source book references it.
        let cover: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT i.id FROM {images} i JOIN {containers} c ON i.id=c.image_id
             WHERE c.entity_id=? AND c.entity_type='book' AND i.type='cover_book' AND i.uploaded_to=?
             AND NOT EXISTS (SELECT 1 FROM {containers} other WHERE other.image_id=i.id
               AND (other.entity_type<>'book' OR other.entity_id<>?)) FOR UPDATE"
        )))
        .bind(book)
        .bind(book)
        .bind(book)
        .fetch_optional(&mut *db)
        .await?;
        if let Some(cover) = cover {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {images} SET type='cover_bookshelf',uploaded_to=? WHERE id=?"
            )))
            .bind(shelf)
            .bind(cover)
            .execute(&mut *db)
            .await?;
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET image_id=? WHERE entity_type='bookshelf' AND entity_id=?"
            )))
            .bind(cover)
            .bind(shelf)
            .execute(&mut *db)
            .await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn lock_conversion_pages(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        chapter: &Entity,
    ) -> DomainResult<Vec<Entity>> {
        let pages = self.lock_chapter_pages(db, chapter.key.id).await?;
        if !self.can_reparent_all(db, actor, &pages).await? {
            return Err(DomainError::Forbidden);
        }
        Ok(pages)
    }

    async fn require_conversion(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        source: &Entity,
    ) -> DomainResult<()> {
        let access = PermissionApplicator::new(self, actor);
        if source.key.kind == EntityType::Page {
            self.require_page_hierarchy_on(db, actor, source.key.id).await?;
        }
        if let Some(book) = source.book_id {
            let parent = self
                .lock_entity(db, EntityKey::new(book, EntityType::Book))
                .await?;
            access.require(db, &parent, Permission::View).await?;
        }
        for permission in [Permission::View, Permission::Update, Permission::Delete] {
            access.require(db, source, permission).await?;
        }
        actor.require(Permission::BookCreateAll)
    }

    async fn convert_chapter_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        chapter: &Entity,
        pages: &[Entity],
        shelf: Option<EntityKey>,
    ) -> DomainResult<(Entity, ActivityEvent)> {
        let book = self
            .insert_conversion_container(db, actor, chapter, EntityType::Book)
            .await?;
        if self
            .copy_conversion_permissions(db, chapter.key, book.key)
            .await?
            == 0
            && let Some(shelf) = shelf
        {
            self.copy_conversion_permissions(db, shelf, book.key).await?;
        }

        if !pages.is_empty() {
            PermissionApplicator::new(self, actor)
                .require(db, &book, Permission::PageCreate)
                .await?;
        }
        for page in pages {
            self.move_row(db, actor, page, book.key.id, None, page.priority)
                .await?;
        }
        if chapter.deleted_at.is_some() {
            let deletions = self.table("deletions");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {deletions} SET deletable_type='book',deletable_id=? WHERE deletable_type='chapter' AND deletable_id=?"
            ))).bind(book.key.id).bind(chapter.key.id).execute(&mut *db).await?;
        }
        JointPermissionBuilder(self)
            .rebuild(db, Some(book.key), None)
            .await?;
        let activity = self
            .record_activity(db, actor.id(), "book_create_from_chapter", book.key, "")
            .await?;
        // Rewrite while the old book is still present, so the hook can resolve the old path.
        for page in pages {
            self.emit_entity_event(db, EntityEvent::Moved(page)).await?;
        }
        self.remove_converted_source(db, chapter).await?;
        self.emit_entity_event(db, EntityEvent::Created(book.key)).await?;
        Ok((book, activity))
    }

    async fn insert_conversion_container(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        source: &Entity,
        kind: EntityType,
    ) -> DomainResult<Entity> {
        let slug = SlugGenerator(self)
            .entity_slug(db, kind, None, &source.name, None)
            .await?;
        let id = self
            .entity_insert(
                db,
                "type,name,slug,created_by,updated_by,owned_by,deleted_at,created_at,updated_at",
                "?,?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP",
            )
            .await?
            .bind(kind.as_str())
            .bind(&source.name)
            .bind(slug)
            .bind(actor.id())
            .bind(actor.id())
            .bind(actor.id())
            .bind(source.deleted_at)
            .insert_id(&mut *db)
            .await?;
        let containers = self.table("entity_container_data");
        let template = if kind == EntityType::Book {
            self.copied_template_id(db, actor, source.key).await?
        } else {
            None
        };
        let copied = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {containers} (entity_id,entity_type,description,description_html,default_template_id)
             SELECT ?,?,description,description_html,? FROM {containers} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(id)
        .bind(kind.as_str())
        .bind(template)
        .bind(source.key.id)
        .bind(source.key.kind.as_str())
        .execute(&mut *db)
        .await?;
        if copied.rows_affected() != 1 {
            return Err(DomainError::NotFound);
        }
        let tags = self.table("tags");
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {tags} (entity_id,entity_type,name,value,\"order\")
             SELECT ?,?,name,value,\"order\" FROM {tags} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(id)
        .bind(kind.as_str())
        .bind(source.key.id)
        .bind(source.key.kind.as_str())
        .execute(&mut *db)
        .await?;
        let entities = self.table("entities");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {entities} WHERE id=? AND type=?"
        )))
        .bind(id)
        .bind(kind.as_str())
        .fetch_one(&mut *db)
        .await?)
    }

    async fn copy_conversion_permissions(
        &self,
        db: &mut DbConn,
        source: EntityKey,
        target: EntityKey,
    ) -> DomainResult<u64> {
        let permissions = self.table("entity_permissions");
        Ok(crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {permissions} (entity_id,entity_type,role_id,\"view\",\"create\",\"update\",\"delete\")
             SELECT ?,?,role_id,\"view\",\"create\",\"update\",\"delete\" FROM {permissions} WHERE entity_id=? AND entity_type=?"
        ))).bind(target.id).bind(target.kind.as_str()).bind(source.id).bind(source.kind.as_str())
            .execute(&mut *db).await?.rows_affected())
    }

    async fn remove_converted_source(&self, db: &mut DbConn, source: &Entity) -> DomainResult<()> {
        crate::trash::TrashCan::new(self).delete_rows(db, source).await?;
        self.emit_entity_event(db, EntityEvent::PermanentlyDeleted(source.key))
            .await
    }
}

pub(crate) fn validate_name(name: &str) -> DomainResult<()> {
    if name.trim().is_empty() || name.trim().chars().count() > 191 {
        return Err(DomainError::Invalid("name must have 1–191 characters"));
    }
    Ok(())
}

pub(crate) fn event(kind: EntityType, create: bool) -> &'static str {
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

    fn single_wiki_pass(input: &str) -> DomainResult<String> {
        purify_wiki_unbatched(input)
    }

    fn wiki_tag_names(html: &str) -> std::collections::BTreeSet<String> {
        dom_query::Document::fragment(html)
            .html_root()
            .descendants_it()
            .filter_map(|node| node.node_name().map(|name| name.to_string()))
            .collect()
    }

    fn assert_repaired_wiki_batches(input: &str, nodes: usize) -> DomainResult<()> {
        let (doc, unrepaired) = wiki_fragment::parse(input, true);
        assert!(!unrepaired, "{input}");
        assert!(doc.html_root().descendants_it().count() > nodes);
        let single = single_wiki_pass(input)?;
        let split = purify_wiki_with_test_limit(input, nodes)?;
        assert_eq!(purify_wiki_with_test_limit(&split, nodes)?, split);
        assert_eq!(ContentOptions::prepare_for_read(&split)?, split);
        assert!(
            wiki_tag_names(&split).is_subset(&wiki_tag_names(&single)),
            "{input} yielded {split}; single pass yielded {single}"
        );
        Ok(())
    }

    #[test]
    fn slugs_and_fallback() {
        assert_eq!(SlugGenerator::slugify("À propos @ Work"), "a-propos-at-work");
        assert_eq!(SlugGenerator::slugify("Foo_bar--baz"), "foo-bar-baz");
        let fallback = SlugGenerator::slugify("???");
        assert_eq!(fallback.len(), 5);
        assert!(fallback.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn purifier_preserves_the_single_call_output() -> DomainResult<()> {
        for input in [
            "<p onclick='x()'>Hello &amp; goodbye</p><script>attack()</script>",
            "<h2 id='outline'>Outline</h2><table><tr><td>Cell</td></tr></table><a href='javascript:x()'>bad</a>",
            "<p><input type='checkbox' checked>Done <input type='checkbox'>Next</p>",
            "<div drawio-diagram='drawing &amp; label'></div><span data-oxshelf-checkbox='checked'>text</span>",
            "<pre><code class='language-mermaid'>flowchart LR</code></pre>",
            "Loose <em>text</em><!-- comment --><p>Unclosed <strong>markup",
        ] {
            let (_, stored) = ContentOptions::default().prepare(input)?;
            assert_eq!(stored, single_wiki_pass(input)?);
            assert_same_reader_tree(&stored, &ContentOptions::prepare_for_read(&stored)?)?;
        }
        Ok(())
    }

    fn assert_same_reader_tree(stored: &str, read: &str) -> DomainResult<()> {
        let document = wiki_fragment::reader_fragment(stored);
        wiki_fragment::ExpectedTree::piece(&document, &[], false).verify(read)
    }

    #[test]
    fn single_call_keeps_its_input_transport_serialization() -> DomainResult<()> {
        let (_, stored) = ContentOptions::default().prepare("<p data-oxshelf-note='draft'>A<br>B</p>")?;
        assert_eq!(stored, "<p>A<br>B</p>");
        let read = ContentOptions::prepare_for_read(&stored)?;
        assert_eq!(read, "<p>A<br />B</p>");
        assert_same_reader_tree(&stored, &read)?;

        for marker in ["data&#45;oxshelf-note", "drawio&#45;diagram"] {
            let input = format!("<p>{marker}<br>Notes</p>");
            let (_, stored) = ContentOptions::default().prepare(&input)?;
            assert_eq!(
                stored,
                format!("<p>{}<br />Notes</p>", marker.replace("&#45;", "-"))
            );
            assert_same_reader_tree(&stored, &ContentOptions::prepare_for_read(&stored)?)?;
        }
        Ok(())
    }

    #[test]
    fn single_call_accepts_exact_byte_limit_with_encoded_transport_marker() -> DomainResult<()> {
        let head = "<pre>data&#45;oxshelf-note\u{a0}\u{a0}\u{a0}";
        let input = format!("{head}{}</pre>", "a".repeat(PURIFIER_BYTES - head.len() - 6));
        assert_eq!(input.len(), PURIFIER_BYTES);
        let (_, stored) = ContentOptions::default().prepare(&input)?;
        assert!(stored == single_wiki_pass(&input)?);
        Ok(())
    }

    #[test]
    fn legacy_read_escapes_oversized_blocks_once_when_transport_marker_is_removed() -> DomainResult<()> {
        let stored = format!(
            "<p data-oxshelf-note='draft'>A</p><pre>{}</pre>",
            "N".repeat(PURIFIER_BYTES)
        );
        let read = ContentOptions::prepare_for_read(&stored)?;
        assert!(read.starts_with("<p>A</p>&lt;pre&gt;"));
        assert!(read.ends_with("&lt;/pre&gt;"));
        Ok(())
    }

    #[test]
    fn purifier_batches_whole_blocks() -> DomainResult<()> {
        let table = format!(
            "<table><tbody>{}</tbody></table>",
            "<tr><td>Cell</td></tr>".repeat(1_500)
        );
        let html = format!(
            "<h2 id='outline'>Outline</h2>{table}{table}<div drawio-diagram='drawing'></div><p><input type='checkbox' checked>Done</p>"
        );
        let clean = purify_wiki(&html)?;
        assert_eq!(clean.matches("<table>").count(), 2);
        assert_eq!(clean.matches("<td>Cell</td>").count(), 3_000);
        assert!(clean.contains(r#"id="outline""#));
        assert!(clean.contains(r#"drawio-diagram="drawing""#));
        assert!(clean.contains(r#"checked="checked" disabled="disabled""#));
        Ok(())
    }

    #[test]
    fn purifier_matches_a_single_call_with_lowered_limits() -> DomainResult<()> {
        for block in [
            "<table class='stock'><tbody><tr><td><code>Cell</code></td></tr></tbody></table>",
            "<ul><li>Outer<ul><li>Inner</li><li><em>Another</em></li></ul></li></ul>",
            "<ol start='3' id='section'><li>First</li><li>Second</li></ol>",
            "<p id='section'>Repeated</p>",
            "<pre>

Notes</pre>",
            "<listing>

Notes</listing>",
            "<p data-oxshelf-note='draft'>First<br>Second</p>",
            "<figure class='photo'><img src='/sample.png'><figcaption>A &amp; B</figcaption></figure>",
            "<p><input type='checkbox' checked>Done <input type='checkbox'>Next</p>",
            "<div drawio-diagram='drawing &amp; label'></div><span data-oxshelf-checkbox='checked'>label</span>",
        ] {
            for repeats in [7, 13, 23] {
                let blocks = vec![block; repeats].join("\u{feff}\r\n");
                let input = format!("{blocks}<div class='section' id='section'>{blocks}</div>");
                assert!(wiki_fragment::parse(&input, true).1, "{input}");
                let single = single_wiki_pass(&input)?;
                assert_eq!(purify_wiki(&input)?, single);
                let mut splits = 0;
                let split = purify_wiki_with(&input, false, &mut |html, transport| {
                    let doc = dom_query::Document::fragment(html);
                    if doc.html_root().descendants_it().count() > 8 {
                        splits += 1;
                        return Err(laravel_rust_purifier::PurifierError::ResourceLimit.into());
                    }
                    purify_wiki_batch(html, transport)
                })?
                .html;
                assert!(splits > 0);
                assert_eq!(split, single, "{block} repeated {repeats} times");
            }
        }
        Ok(())
    }

    #[test]
    fn interior_feff_survives_batching() -> DomainResult<()> {
        let input = "<p>One</p>\u{feff}<p>Two</p>";
        assert!(wiki_parses_without_repairs(input));
        assert_eq!(purify_wiki_with_test_limit(input, 3)?, single_wiki_pass(input)?);
        Ok(())
    }

    #[test]
    fn interior_feff_survives_production_batches() -> DomainResult<()> {
        let input = format!(
            "<p>{}</p>\u{feff}<p>{}</p>",
            "a".repeat(800_000),
            "b".repeat(300_000)
        );
        assert!(wiki_parses_without_repairs(&input));
        assert_eq!(purify_wiki(&input)?.matches('\u{feff}').count(), 1);
        Ok(())
    }

    #[test]
    fn interior_feff_respects_the_text_piece_byte_limit() -> DomainResult<()> {
        for text in [
            format!("{}\u{feff}", "a".repeat(PURIFIER_BYTES - 3)),
            format!("\u{feff}{}", "a".repeat(PURIFIER_BYTES - 3)),
        ] {
            let page = format!("<p>Intro</p>{text}");
            assert!(wiki_parses_without_repairs(&page));
            assert!(purify_wiki(&page)? == page);

            for oversized in [
                format!("{page}a"),
                format!("<p>Intro</p>{}", "a".repeat(PURIFIER_BYTES + 1)),
            ] {
                assert!(matches!(
                    purify_wiki(&oversized),
                    Err(DomainError::Html(
                        laravel_rust_purifier::PurifierError::ResourceLimit
                    ))
                ));
            }
        }
        let text = format!("{}\u{feff}", "a".repeat(PURIFIER_BYTES - 3));
        assert!(single_wiki_pass(&text)? == text);
        Ok(())
    }

    #[test]
    fn interior_feff_survives_removal_of_the_next_batch_prefix() -> DomainResult<()> {
        for input in [
            "<p>One</p><!-- note -->\u{feff}<p>Two</p>",
            "<p>One<input type='checkbox'></p><!-- note -->\u{feff}<p>Two</p>",
        ] {
            let single = single_wiki_pass(input)?;
            assert_eq!(single.matches('\u{feff}').count(), 1);
            assert_eq!(purify_wiki_with_test_limit(input, 4)?, single);
        }
        Ok(())
    }

    #[test]
    fn purifier_deduplicates_between_top_level_batches() -> DomainResult<()> {
        let input = "<p id='section'>One</p><p id='section'>Two</p>";
        assert_eq!(purify_wiki_with_test_limit(input, 3)?, single_wiki_pass(input)?);

        let input = format!(
            "<p id='section'>{}</p><p id='section'>{}</p>",
            "a".repeat(530_000),
            "b".repeat(530_000)
        );
        let clean = purify_wiki(&input)?;
        assert_eq!(clean.matches(r#"id="section""#).count(), 1);
        assert!(clean.ends_with(&format!("<p>{}</p>", "b".repeat(530_000))));
        for input in [
            "<p id='section'>One</p><pre id='section'>\n\n&lt;br&gt;</pre>",
            "<p id='section'><input type='checkbox'>One</p><p id='section'><img src='/sample.png'></p>",
        ] {
            assert_eq!(
                purify_wiki_with_test_limit(input, 3)?,
                single_wiki_pass(input)?,
                "{input}"
            );
        }
        Ok(())
    }

    #[test]
    fn purifier_matches_a_single_call_on_generated_pages() -> DomainResult<()> {
        use rand::{RngExt, SeedableRng, rngs::StdRng};
        use std::fmt::Write as _;

        let mut rng = StdRng::seed_from_u64(0x5E_C710);
        for case in 0..256 {
            let mut input = String::new();
            for _ in 0..rng.random_range(5..12) {
                if !input.is_empty() {
                    input.push_str(match rng.random_range(0..5) {
                        0 => "\u{feff}",
                        1 => "\u{feff}\u{feff}",
                        2 => "\r\n\t",
                        3 => "<!-- note -->\u{feff}",
                        _ => "",
                    });
                }
                let id = rng.random_range(0..5);
                match rng.random_range(0..8) {
                    0 => write!(input, "<h2 id='id-{id}'>A &amp; B</h2>"),
                    1 => write!(input, "<p id='id-{id}' class='x'>&lt;em&gt; id=\"id-{id}\"</p>"),
                    2 => write!(input, "<ul id='id-{id}'><li>One<ul id='id-2'><li>Two</li></ul></li><li>Three</li></ul>"),
                    3 => write!(input, "<table id='id-{id}'><tbody><tr><td><table id='id-0'><tbody><tr><td>Cell</td></tr></tbody></table></td></tr><tr><td>More</td></tr></tbody></table>"),
                    4 => write!(input, "<pre>\n\nNotes</pre>"),
                    5 => write!(input, "<listing>\n\nNotes</listing>"),
                    6 => write!(input, "<p data-oxshelf-note='draft'>First<br>Second</p>"),
                    _ => write!(input, "<div id='id-{id}'><p id='id-1'>One</p><p id='id-0'>Two</p></div>"),
                }.unwrap();
            }
            if case % 2 == 0 {
                input = format!("<div id='id-0'>{input}</div>");
            }
            assert!(wiki_fragment::parse(&input, true).1, "{input}");
            let split = purify_wiki_with(&input, false, &mut wiki_clean_with_node_limit(18))?.html;
            assert_eq!(split, single_wiki_pass(&input)?, "case {case}: {input}");

            let malformed = match rng.random_range(0..5) {
                0 => "<table>caption<tr><td>cell</table>",
                1 => "<p><b>first<i>next</b> last</i>",
                2 => "<ul><li>first<li>second</ul>",
                3 => "</aside>",
                _ => "<p>unclosed",
            };
            let broken = format!("{input}{malformed}{}", "<p>marker</p>".repeat(10));
            assert_repaired_wiki_batches(&broken, 18)?;
        }
        Ok(())
    }

    #[test]
    fn purifier_preserves_read_bytes_and_join_trees_across_mixed_pages() -> DomainResult<()> {
        use laravel_rust_purifier::PurifierError::{ResourceLimit, UnstableFragment};
        use rand::{RngExt, SeedableRng, rngs::StdRng, seq::SliceRandom};

        let mut rng = StdRng::seed_from_u64(0xB0_1F_EE);
        let boms = [
            "\u{feff}Notes",
            "No\u{feff}tes",
            "Notes\u{feff}",
            "\u{feff}\u{feff}",
        ];
        let markers = [
            "",
            "<input type='checkbox' checked>",
            "<div drawio-diagram='Drawing &amp; label'></div>",
            "<p data-oxshelf-note='draft'>A<br>B</p><input type='text'>",
        ];
        for (marker_case, marker) in markers.into_iter().enumerate() {
            for repair in ["", "</aside>"] {
                for (encoded_case, encoded) in ["", "data&#45;oxshelf-note", "drawio&#45;diagram"]
                    .into_iter()
                    .enumerate()
                {
                    for split_text in [false, true] {
                        let label = format!(
                            "marker={marker_case}, repaired={}, encoded={encoded_case}, comment={split_text}",
                            !repair.is_empty()
                        );
                        let mut node_accepted = 0;
                        let mut byte_accepted = 0;
                        for case in 0..32 {
                            let mut blocks = [
                                format!(
                                    "<pre id='shared'>{}Notes</pre>",
                                    "\n".repeat(rng.random_range(0..5))
                                ),
                                format!("<listing>{}Sample</listing>", "\n".repeat(rng.random_range(0..5))),
                                format!(
                                    "<textarea>{}Discard</textarea>",
                                    "\n".repeat(rng.random_range(0..5))
                                ),
                                format!("<!-- note -->{}", boms[rng.random_range(0..boms.len())]),
                                "<p id='shared'>Closing<br>notes</p>".into(),
                            ];
                            blocks.shuffle(&mut rng);
                            let suffix = if split_text {
                                format!("<p>Boundary</p>x&amp;<!--gap-->\u{feff}{}", "a".repeat(12))
                            } else {
                                String::new()
                            };
                            let input = format!(
                                "<p id='shared'>Intro</p>{marker}<p>{encoded}</p>{}{suffix}{repair}",
                                blocks.concat()
                            );
                            assert_eq!(wiki_uses_transport(&input), !marker.is_empty(), "{label}");
                            assert_eq!(wiki_parses_without_repairs(&input), repair.is_empty(), "{label}");

                            let (_, stored) = ContentOptions::default().prepare(&input)?;
                            assert_same_reader_tree(&stored, &ContentOptions::prepare_for_read(&stored)?)?;

                            let nodes = 6;
                            match purify_wiki_with_test_limit(&input, nodes) {
                                Ok(split) => {
                                    node_accepted += 1;
                                    assert_eq!(ContentOptions::prepare_for_read(&split)?, split, "{label}");
                                    if repair.is_empty() {
                                        assert_eq!(split, stored, "{label}");
                                    } else {
                                        let pass = purify_wiki_pass(
                                            &input,
                                            false,
                                            &mut wiki_clean_with_node_limit(nodes),
                                        )?;
                                        pass.tree.expect("a verified repaired join").verify(&split)?;
                                    }
                                }
                                Err(DomainError::Html(ResourceLimit | UnstableFragment)) => {}
                                Err(error) => return Err(error),
                            }

                            // Run a real byte-limit case in every combination.
                            if case == 0 {
                                let large_suffix = if split_text {
                                    format!(
                                        "<p>Boundary</p>{}&amp;<!--gap-->\u{feff}{}",
                                        "a".repeat(100_000),
                                        "b".repeat(PURIFIER_BYTES - 3)
                                    )
                                } else {
                                    format!("<p>{}</p><p>{}</p>", "a".repeat(600_000), "b".repeat(600_000))
                                };
                                let large = format!("{input}{large_suffix}");
                                assert!(large.len() > PURIFIER_BYTES, "{label}");
                                match ContentOptions::default().prepare(&large) {
                                    Ok((_, stored)) => {
                                        byte_accepted += 1;
                                        assert!(
                                            ContentOptions::prepare_for_read(&stored)? == stored,
                                            "{label}"
                                        );
                                        if !repair.is_empty() {
                                            let pass =
                                                purify_wiki_pass(&large, false, &mut purify_wiki_batch)?;
                                            pass.tree.expect("a verified repaired join").verify(&stored)?;
                                        }
                                    }
                                    Err(DomainError::Html(ResourceLimit | UnstableFragment)) => {}
                                    Err(error) => return Err(error),
                                }
                            }
                        }
                        eprintln!(
                            "{label}: 32 short, {node_accepted}/32 node-batched, {byte_accepted}/1 byte-batched accepted"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn unsplittable_blocks_use_the_serialized_byte_limit() -> DomainResult<()> {
        use laravel_rust_purifier::PurifierError::ResourceLimit;

        let block = format!("<pre>{}</pre>", "a".repeat(PURIFIER_BYTES - "<pre></pre>".len()));
        assert_eq!(block.len(), PURIFIER_BYTES);
        let input = format!("<p>Intro</p>{block}");
        let (_, stored) = ContentOptions::default().prepare(&input)?;
        assert!(stored == input);
        assert!(ContentOptions::prepare_for_read(&stored)? == stored);

        for oversized in [
            format!("<p>Intro</p><pre>a{}", &block["<pre>".len()..]),
            format!("<p>Intro</p>{}\u{a0}\u{feff}", "a".repeat(PURIFIER_BYTES - 5)),
            format!(
                "<p>Intro</p><pre>\u{feff}{}</pre>",
                "a".repeat(PURIFIER_BYTES - 14)
            ),
        ] {
            assert!(matches!(
                ContentOptions::default().prepare(&oversized),
                Err(DomainError::Html(ResourceLimit))
            ));
        }
        Ok(())
    }

    #[test]
    fn writes_refuse_batched_text_that_changes_on_read() {
        let tail = format!("\u{feff}{}", "a".repeat(PURIFIER_BYTES - 3));
        let input = format!("<p>Intro</p>x&amp;<!--gap-->{tail}");
        assert!(matches!(
            ContentOptions::default().prepare(&input),
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::UnstableFragment
            ))
        ));
    }

    #[test]
    fn purifier_batches_parser_repairs() -> DomainResult<()> {
        for input in [
            "<div><table>caption<tr><td>cell</table><p>marker</p></div>",
            "<div><p><b>first<i>next</b> last</i><p>marker</p></div>",
            "<div><p>unclosed",
            "<div><p>one</p></aside><p>two</p></div>",
            "<table><tr><td>implied table group</td></tr></table><p>marker</p>",
            "<ul><li>Record tray <id></li></ul><p data-oxshelf-note='draft'>Spool<br>Thread</p>",
        ] {
            let (_, stored) = ContentOptions::default().prepare(input)?;
            assert_eq!(stored, single_wiki_pass(input)?);
            assert_same_reader_tree(&stored, &ContentOptions::prepare_for_read(&stored)?)?;
            let input = format!("{input}{}", "<p>Other content</p>".repeat(8));
            assert_repaired_wiki_batches(&input, 10)?;
        }
        Ok(())
    }

    #[test]
    fn purifier_refuses_a_repaired_join_that_changes_the_tree() {
        let input = "<p>First</p></aside><p>Second</p>";
        assert!(!wiki_parses_without_repairs(input));
        let result = purify_wiki_with(input, false, &mut |html, transport| {
            use laravel_rust_purifier::PurifierError::ResourceLimit;

            if dom_query::Document::fragment(html)
                .html_root()
                .descendants_it()
                .count()
                > 2
            {
                return Err(ResourceLimit.into());
            }
            let clean = purify_wiki_batch(html, transport)?;
            if clean == "<p>First</p>" {
                // In isolation the parser closes the cell and table at EOF.
                // In the join the next piece becomes a child of the open cell.
                return Ok("<table><tbody><tr><td>First".into());
            }
            Ok(clean)
        });
        assert!(matches!(
            result,
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::UnstableFragment
            ))
        ));
    }

    #[test]
    fn purifier_refuses_a_recheck_that_changes_the_verified_tree() {
        let input = "<p>First</p></aside><p>Second</p>";
        let joined = "<p>First</p><p>Second</p>";
        let mut rechecks = 0;
        let result = purify_wiki_with(input, false, &mut |html, transport| {
            use laravel_rust_purifier::PurifierError::ResourceLimit;

            if html == joined && rechecks == 1 {
                rechecks += 1;
                return Ok("<p>First</p><p>Changed</p>".into());
            }
            if html == joined || html == input {
                rechecks += usize::from(html == joined);
                return Err(ResourceLimit.into());
            }
            purify_wiki_batch(html, transport)
        });
        assert_eq!(rechecks, 2);
        assert!(matches!(
            result,
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::UnstableFragment
            ))
        ));
    }

    #[test]
    fn final_tree_matches_the_first_verified_join() -> DomainResult<()> {
        let page = format!(
            "<input type='checkbox'><pre>\n\n\n\n\nNotes</pre></aside><p>{}</p><p>{}</p>",
            "a".repeat(600_000),
            "b".repeat(600_000)
        );
        assert!(!wiki_parses_without_repairs(&page));
        let pass = purify_wiki_pass(&page, false, &mut purify_wiki_batch)?;
        let final_html = purify_wiki(&page)?;
        pass.tree.expect("a verified repaired join").verify(&final_html)?;
        assert_eq!(
            wiki_fragment::reader_fragment(&final_html)
                .select("pre")
                .text()
                .as_ref(),
            "\n\n\n\nNotes"
        );
        Ok(())
    }

    #[test]
    fn purifier_preserves_initial_line_feeds_through_writes_and_reads() -> DomainResult<()> {
        for tag in ["pre", "listing"] {
            for marker in ["", "<input type='checkbox'>"] {
                for count in 1..=5 {
                    let page = format!("{marker}<{tag}>{}Notes</{tag}>", "\n".repeat(count));
                    let (_, stored) = ContentOptions::default().prepare(&page)?;
                    assert_eq!(ContentOptions::prepare_for_read(&stored)?, stored);
                    let text = |html: &str| wiki_fragment::reader_fragment(html).html_root().text();
                    assert_eq!(text(&stored), text(&page), "{page:?}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn legacy_checkbox_page_with_one_pre_line_feed_keeps_its_reader_tree() -> DomainResult<()> {
        let stored = "<input type=\"checkbox\" disabled=\"disabled\"><pre>\nNotes</pre>";
        let read = ContentOptions::prepare_for_read(stored)?;
        assert_eq!(
            wiki_fragment::reader_fragment(&read)
                .select("pre")
                .text()
                .as_ref(),
            "Notes"
        );
        assert_same_reader_tree(stored, &read)
    }

    #[test]
    fn legacy_checkbox_pages_keep_the_remaining_pre_line_feeds() -> DomainResult<()> {
        let stored = "<input type=\"checkbox\" disabled=\"disabled\"><pre>\n\n\nNotes</pre>";
        assert_eq!(ContentOptions::prepare_for_read(stored)?, stored);
        Ok(())
    }

    #[test]
    fn repaired_placeholder_lists_remain_readable_after_batching() -> DomainResult<()> {
        let small = "<ul><li>Compare sample <job></li><li>Record tray <id></li></ul>";
        assert_repaired_wiki_batches(small, 6)?;

        let html = format!("<ul>{}</ul>", "<li>Run with <job> and <host></li>".repeat(4_300));
        assert!(!wiki_parses_without_repairs(&html));
        let clean = purify_wiki(&html)?;
        assert_eq!(clean.matches("<li>Run with  and </li>").count(), 4_300);
        assert_eq!(ContentOptions::prepare_for_read(&clean)?, clean);
        Ok(())
    }

    #[test]
    fn repaired_batch_tree_includes_restored_controls_and_unique_ids() -> DomainResult<()> {
        let input = concat!(
            "<div id='section'><p>Checkbox <input type='checkbox' checked></p>",
            "<div drawio-diagram='drawing &amp; label'></div><p id='shared'>One</p>",
            "<p id='shared'>Two</p><!-- note -->text</aside> after</div>"
        );
        assert_repaired_wiki_batches(input, 6)?;
        let clean = purify_wiki_with_test_limit(input, 6)?;
        assert!(clean.contains(r#"type="checkbox" checked="checked" disabled="disabled""#));
        assert!(clean.contains(r#"drawio-diagram="drawing &amp; label""#));
        assert_eq!(clean.matches(r#"id="shared""#).count(), 1);
        Ok(())
    }

    #[test]
    fn purifier_batches_a_large_table_with_an_implied_body() -> DomainResult<()> {
        let html = format!("<table>{}</table>", "<tr><td>Cell</td></tr>".repeat(3_000));
        assert!(!wiki_fragment::parse(&html, true).1);
        assert!(matches!(
            single_wiki_pass(&html),
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::ResourceLimit
            ))
        ));
        let clean = purify_wiki(&html)?;
        assert!(clean.starts_with("<table><tbody>"));
        assert_eq!(clean.matches("<td>Cell</td>").count(), 3_000);
        assert_eq!(ContentOptions::prepare_for_read(&clean)?, clean);
        Ok(())
    }

    #[test]
    fn purifier_batches_markdown_with_unclosed_unknown_tags_in_list_items() -> DomainResult<()> {
        let markdown = format!(
            concat!(
                "# Workshop inventory\n\n{}\n",
                "| Part | Quantity |\n| --- | --- |\n| Spool | 3 |\n\n",
                "| Tray | Label |\n| --- | --- |\n| 1 | Thread |\n"
            ),
            "- Compare sample <job> with tray <n> and record <id>\n".repeat(4_300)
        );
        let html = crate::markdown::render_markdown(&markdown)?;
        assert!(!wiki_fragment::parse(&html, true).1);
        assert!(matches!(
            single_wiki_pass(&html),
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::ResourceLimit
            ))
        ));
        let clean = purify_wiki(&html)?;
        assert_eq!(clean.matches("<li>").count(), 4_300);
        assert_eq!(clean.matches("<table>").count(), 2);
        assert!(clean.contains("<td>Spool</td>"));
        for tag in ["<job>", "<n>", "<id>"] {
            assert!(!clean.contains(tag));
        }
        assert_eq!(ContentOptions::prepare_for_read(&clean)?, clean);
        Ok(())
    }

    #[test]
    fn purifier_batches_markdown_tables_lists_and_literal_code() -> DomainResult<()> {
        let markdown = format!(
            "| Label | Count |\n| --- | --- |\n{}\n{}\n```html\n<table>caption<tr><td>cell</table>\n```",
            "| Stock | 3 |\n".repeat(1_500),
            "- [x] Done\n".repeat(1_500)
        );
        let html = crate::markdown::render_markdown(&markdown)?;
        assert!(matches!(
            single_wiki_pass(&html),
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::ResourceLimit
            ))
        ));
        let clean = purify_wiki(&html)?;
        assert_eq!(clean.matches("<td>Stock</td>").count(), 1_500);
        assert_eq!(
            clean.matches(r#"checked="checked" disabled="disabled""#).count(),
            1_500
        );
        assert!(clean.contains("&lt;table&gt;caption&lt;tr&gt;&lt;td&gt;cell&lt;/table&gt;"));
        Ok(())
    }

    #[test]
    fn purifier_keeps_hostile_boundary_nodes_in_their_parent_context() -> DomainResult<()> {
        for (input, selector, wrapper) in [
            (
                concat!(
                    "<table class='outer'><tbody>",
                    "<tr><td rowspan='2'><table><tbody><tr><td>Nested</td></tr></tbody></table></td>",
                    "<td title='</tr><script>discard()</script>' onclick='discard()'><b>Left</b></td></tr>",
                    "<tr><td><script>discard()</script><a href='javascript:discard()'>Right</a></td></tr>",
                    "</tbody></table>"
                ),
                "table.outer > tbody > tr",
                r#"<table class="outer"><tbody>"#,
            ),
            (
                concat!(
                    "<ul>",
                    "<li title='</li><img onerror=discard()>' onclick='discard()'><b>Left</b></li>",
                    "<li><script>discard()</script><a href='javascript:discard()'>Right</a></li>",
                    "</ul>"
                ),
                "ul > li",
                "<ul>",
            ),
        ] {
            let single = single_wiki_pass(input)?;
            let mut batches = 0;
            let split = purify_wiki_with(input, false, &mut |html, _| {
                let doc = dom_query::Document::fragment(html);
                let count = doc.select(selector).length();
                if count > 1 {
                    return Err(laravel_rust_purifier::PurifierError::ResourceLimit.into());
                }
                assert_eq!(count, 1);
                assert!(html.starts_with(wrapper), "{html}");
                batches += 1;
                single_wiki_pass(html)
            })?
            .html;
            assert_eq!(batches, 2);
            assert_eq!(split, single);
            for forbidden in ["<script", "onclick", "onerror", "javascript:"] {
                assert!(!split.contains(forbidden), "{split}");
            }
            let doc = dom_query::Document::fragment(split.as_str());
            assert_eq!(doc.html_root().children_it(false).count(), 1);
            assert_eq!(doc.select(selector).length(), 2);
        }
        Ok(())
    }

    #[test]
    fn purifier_rejects_a_missing_wrapper() {
        let input = format!("<form>{}</form>", "<p>Cell</p>".repeat(4_200));
        assert!(matches!(
            purify_wiki(&input),
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::ResourceLimit
            ))
        ));
    }

    #[test]
    fn purifier_splits_a_large_table() -> DomainResult<()> {
        let cell = r#"<td style="text-align:right"><a href="https://example.test/guide">Guide</a> <code>item</code></td>"#;
        let row = format!("<tr>{}</tr>", cell.repeat(3));
        let html = format!(
            r#"<table class="inventory" id="stock" onclick="discard()"><thead><tr><th>One</th><th>Two</th><th>Three</th></tr></thead><tbody>{}</tbody></table>"#,
            row.repeat(3_000)
        );
        let clean = purify_wiki(&html)?;
        let doc = dom_query::Document::fragment(clean.as_str());
        assert_eq!(doc.select("table.inventory#stock").length(), 1);
        assert_eq!(doc.select("thead th").length(), 3);
        assert_eq!(doc.select("tbody > tr").length(), 3_000);
        assert_eq!(doc.select("td[style] > a[href]").length(), 9_000);
        assert_eq!(doc.select("td > code").length(), 9_000);
        assert!(!clean.contains("onclick"));
        assert_eq!(purify_wiki(&clean)?, clean);
        Ok(())
    }

    #[test]
    fn purifier_cleans_large_table_cells_the_same_as_small_ones() -> DomainResult<()> {
        let hostile = concat!(
            "<script>discard()</script><a href='javascript:discard()'>link</a>",
            "<img src=x onerror='discard()'><iframe>frame</iframe><style>body{color:red}</style>"
        );
        let row = format!("<tr><td>{hostile}</td></tr>");
        let small = single_wiki_pass(&format!("<table><tbody>{row}</tbody></table>"))?;
        let expected = dom_query::Document::fragment(small.as_str())
            .select("td")
            .inner_html();
        let html = format!("<table><tbody>{}</tbody></table>", row.repeat(3_000));
        let clean = purify_wiki(&html)?;
        let doc = dom_query::Document::fragment(clean.as_str());
        let cells = doc.select("td");
        assert_eq!(cells.length(), 3_000);
        assert!(cells.nodes().iter().all(|cell| cell.inner_html() == expected));
        Ok(())
    }

    #[test]
    fn purifier_splits_large_lists() -> DomainResult<()> {
        let items = format!(
            "{}{}",
            "<li>Cell</li>".repeat(4_200),
            "<li><code>Extra</code></li>".repeat(800)
        );
        for (html, selector) in [
            (format!("<ul>{items}</ul>"), "ul > li"),
            (
                format!("<ol><li>Outer<ul>{items}</ul></li></ol>"),
                "ol > li > ul > li",
            ),
        ] {
            let clean = purify_wiki(&html)?;
            let doc = dom_query::Document::fragment(clean.as_str());
            assert_eq!(doc.select(selector).length(), 5_000);
            assert_eq!(clean.matches("<li>Cell</li>").count(), 4_200);
        }
        Ok(())
    }

    #[test]
    fn purifier_bounds_descent_into_oversized_elements() {
        let html = format!(
            "{}{}{}",
            "<div>".repeat(10),
            "<p>Cell</p>".repeat(4_200),
            "</div>".repeat(10)
        );
        assert!(matches!(
            purify_wiki(&html),
            Err(DomainError::Html(
                laravel_rust_purifier::PurifierError::ResourceLimit
            ))
        ));
    }

    #[test]
    fn legacy_read_escapes_the_entire_block_if_a_child_cannot_be_split() -> DomainResult<()> {
        let block = format!("<div><p>First</p><pre>{}</pre></div>", "x".repeat(PURIFIER_BYTES));
        let clean = purify_wiki_for_legacy_read(&format!("<p>Before</p>{block}<p>After</p>"))?;
        assert!(clean.starts_with("<p>Before</p>&lt;div&gt;&lt;p&gt;First&lt;/p&gt;&lt;pre&gt;"));
        assert!(clean.ends_with("&lt;/pre&gt;&lt;/div&gt;<p>After</p>"));
        Ok(())
    }

    #[test]
    fn purifier_rejects_an_oversized_single_block() {
        for html in [
            format!("<p>{}</p>", "x".repeat(1024 * 1024)),
            format!("<pre>{}</pre>", "x".repeat(1024 * 1024)),
        ] {
            assert!(matches!(
                purify_wiki(&html),
                Err(DomainError::Html(
                    laravel_rust_purifier::PurifierError::ResourceLimit
                ))
            ));
        }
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
