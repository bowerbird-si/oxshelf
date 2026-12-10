use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainResult,
    hooks::{DomainHook, EntityEvent, HookFuture},
    models::EntityKey,
    references::blank_include_tags,
    repository::Repository,
    schema::TablePrefix,
};
use dom_query::Document;
use sqlx::AssertSqlSafe;
use std::collections::BTreeMap;

pub(super) const DELIMITERS: &str = " \n\t.-,!?:;()[]{}<>`'\"«»";
pub(super) const SOFT: &str = ".-";

/// Maintains the published-entity search index inside repository write transactions.
///
/// ```
/// use oxshelf_core::{repository::Repository, search::SearchIndex};
/// # fn enable(repo: Repository) {
/// let repo = repo.with_domain_hook(SearchIndex);
/// # }
/// ```
pub struct SearchIndex;

impl SearchIndex {
    /// Rebuilds the whole index, including entities created before hooks were installed.
    ///
    /// ```no_run
    /// # async fn rebuild(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// oxshelf_core::search::SearchIndex::backfill(repo).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn backfill(repo: &Repository) -> DomainResult<()> {
        Self::backfill_with_progress(repo, |_| Ok(())).await
    }

    /// Rebuilds the index and reports how many entities each committed batch processed.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// oxshelf_core::search::SearchIndex::backfill_with_progress(repo, |total| {
    ///     eprintln!("{total} entities processed");
    ///     Ok(())
    /// }).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn backfill_with_progress(
        repo: &Repository,
        mut progress: impl FnMut(usize) -> std::io::Result<()>,
    ) -> DomainResult<()> {
        let mut total = 0;
        let mut cursor = None;
        loop {
            let mut tx = repo.begin_domain_transaction().await?;
            let batch = crate::references::entity_batch(tx.conn(), &repo.prefix, cursor, 250).await?;
            for &key in &batch {
                Self::refresh(tx.conn(), &repo.prefix, key).await?;
            }
            tx.commit().await?;
            total += batch.len();
            if !batch.is_empty() {
                progress(total).map_err(sqlx::Error::Io)?;
            }
            cursor = batch.last().copied();
            if batch.len() < 250 {
                break;
            }
        }
        let terms = repo.table("search_terms");
        crate::references::prune_orphans(repo, &terms, "entity_id", "entity_type").await
    }

    pub(crate) async fn refresh(db: &mut DbConn, prefix: &TablePrefix, key: EntityKey) -> DomainResult<()> {
        let terms = prefix.quoted_table(db.kind(), "search_terms");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {terms} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *db)
        .await?;
        let e = prefix.quoted_table(db.kind(), "entities");
        let p = prefix.quoted_table(db.kind(), "entity_page_data");
        let c = prefix.quoted_table(db.kind(), "entity_container_data");
        let row: Option<(String, Option<String>, Option<String>)> =
            crate::db::query_as(AssertSqlSafe(format!(
            "SELECT e.name,p.html,c.description FROM {e} e LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
             LEFT JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type
             WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)"
        )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_optional(&mut *db)
            .await?;
        let Some((name, html, description)) = row else {
            return Ok(());
        };
        let tags = prefix.quoted_table(db.kind(), "tags");
        let tags: Vec<(String, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT name,value FROM {tags} WHERE entity_id=? AND entity_type=?"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_all(&mut *db)
        .await?;
        let body = scores(
            &name,
            html.as_deref(),
            description.as_deref().unwrap_or_default(),
            &tags,
        );
        let rows: Vec<_> = body.into_iter().collect();
        for chunk in rows.chunks(500) {
            let mut query =
                QueryBuilder::new(format!("INSERT INTO {terms} (term,score,entity_id,entity_type) "));
            query.push_values(chunk, |mut row, (term, doubled_score)| {
                let score = (doubled_score / 2 + doubled_score % 2).min(i32::MAX as u64) as i32;
                row.push_bind(term)
                    .push_bind(score)
                    .push_bind(key.id)
                    .push_bind(key.kind.as_str());
            });
            query.build().execute(&mut *db).await?;
        }
        Ok(())
    }
}

impl DomainHook for SearchIndex {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(Self::refresh(db, prefix, event.key()))
    }
}

fn counts(text: &str) -> BTreeMap<String, u64> {
    let mut result = BTreeMap::new();
    let mut emit = |token: &str| {
        if !matches!(token, "" | "0") {
            let key = token.to_lowercase().chars().take(180).collect();
            *result.entry(key).or_default() += 1;
        }
    };
    let mut start = 0;
    let mut previous = None;
    let mut compound = String::new();
    let mut parts = 0;
    for (end, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        if !DELIMITERS.contains(c) {
            continue;
        }
        let token = &text[start..end];
        if let Some(soft) = previous.filter(|&d| SOFT.contains(d) && !token.is_empty()) {
            compound.push(soft);
            compound.push_str(token);
            parts += 1;
        } else {
            if parts > 1 {
                emit(&compound);
            }
            compound.clear();
            compound.push_str(token);
            parts = 1;
        }
        emit(token);
        start = end + c.len_utf8();
        previous = Some(c);
    }
    if parts > 1 {
        emit(&compound);
    }
    result
}

fn scores(
    name: &str,
    html: Option<&str>,
    description: &str,
    tags: &[(String, String)],
) -> BTreeMap<String, u64> {
    let mut result = BTreeMap::new();
    // Work in half-points to preserve h6 fractions until MySQL integer storage.
    let mut add = |text: &str, numerator, divisor| {
        for (term, count) in counts(text) {
            *result.entry(term).or_default() += count * numerator / divisor;
        }
    };
    add(name, if html.is_some() { 80 } else { 96 }, 1);
    if let Some(html) = html {
        let doc = Document::fragment(html);
        doc.select("script,style,template").remove();
        for br in doc.select("br").nodes() {
            br.replace_with_html("\n");
        }
        for node in doc.html_root().children() {
            let weight = match node.node_name().as_deref() {
                Some("h1") => 20,
                Some("h2") => 10,
                Some("h3") => 8,
                Some("h4") => 6,
                Some("h5") => 4,
                Some("h6") => 3,
                _ => 2,
            };
            let text = blank_include_tags(node.text().trim()).replace('\u{a0}', " ");
            add(&text, weight, 1);
        }
    } else {
        for (term, count) in counts(description) {
            *result.entry(term).or_default() += (count * 6 / 5) * 2;
        }
    }
    for (name, value) in tags {
        for (term, count) in counts(name) {
            *result.entry(term).or_default() += count * 6;
        }
        for (term, count) in counts(value) {
            *result.entry(term).or_default() += count * 10;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compounds_and_weights() {
        let scores = scores(
            "CAFÉ-Ver.2",
            Some("<h1>Café</h1><h6>one one</h6><p>one<br>two {{@123}}</p>"),
            "",
            &[("Café".into(), "Café".into())],
        );
        assert_eq!(scores["café"], 116);
        assert_eq!(scores["café-ver.2"], 80);
        assert_eq!(scores["one"], 8);
        assert_eq!(scores["two"], 2);
        assert!(!scores.contains_key("123"));
        assert_eq!(
            super::scores("Book book", None, "book book book", &[])["book"],
            198
        );
    }
}
