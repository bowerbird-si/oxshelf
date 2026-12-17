//! Bounded, permission-filtered near-duplicate page report (`/settings/duplicates`).

use super::{Method, Response, Result, WebRequest, forbidden, method_not_allowed, missing};
use oxshelf_core::{
    models::EntityType,
    permissions::Permission,
    search::{DuplicateDetector, DuplicateOptions, EmbeddingIndex},
};
use serde_json::json;

pub(super) fn allowed(path: &[&str]) -> Option<&'static str> {
    match path {
        ["settings", "duplicates"] => Some("GET, HEAD"),
        ["settings", "duplicates", "reindex"] => Some("POST"),
        _ => None,
    }
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    match path {
        ["settings", "duplicates"] => {
            if !matches!(req.method, Method::GET | Method::HEAD) {
                return Err(method_not_allowed());
            }
            index(req).await
        }
        ["settings", "duplicates", "reindex"] => {
            if req.method != Method::POST {
                return Err(method_not_allowed());
            }
            reindex(req).await
        }
        _ => Err(missing()),
    }
}

async fn index(req: &WebRequest<'_>) -> Result<Response> {
    let actor = req.member()?;
    let book_id = req
        .query
        .get("book")
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|id| *id > 0);
    let threshold = req
        .query
        .get("threshold")
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .map_or(0.85, |value| value.clamp(0.50, 0.9999));

    let visible_books = req
        .app
        .repo
        .list_visible_entities(actor, EntityType::Book)
        .await?;
    let mut books: Vec<_> = visible_books
        .into_iter()
        .map(|book| {
            json!({
                "id": book.key.id,
                "name": book.name,
                "selected": book_id == Some(book.key.id),
            })
        })
        .collect();
    books.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["name"].as_str().unwrap_or_default())
    });

    let thresholds = [
        ("0.75", "75%"),
        ("0.80", "80%"),
        ("0.85", "85%"),
        ("0.90", "90%"),
        ("0.95", "95%"),
    ]
    .map(|(value, label)| {
        let parsed = value.parse::<f64>().unwrap_or(0.85);
        json!({
            "value": value,
            "label": label,
            "selected": (threshold - parsed).abs() < 0.005,
        })
    });

    let Some(provider) = req.app.embedding_provider() else {
        return req
            .render(
                "settings.duplicates",
                json!({
                    "page_title": "Near-duplicate pages",
                    "enabled": false,
                    "provider_label": "none",
                    "model": "",
                    "books": books,
                    "thresholds": thresholds,
                    "selected_book": book_id.map(|id| id.to_string()).unwrap_or_default(),
                    "threshold": format!("{threshold:.2}"),
                    "pairs": [],
                    "scanned_pages": 0,
                    "indexed_pages": 0,
                    "total_visible_pages": 0,
                    "total_pairs": 0,
                    "truncated": false,
                }),
            )
            .await;
    };

    let report = DuplicateDetector::new(&req.app.repo, actor)
        .find(
            provider.model(),
            provider.configured_dimensions(),
            DuplicateOptions {
                book_id,
                threshold,
                ..DuplicateOptions::default()
            },
        )
        .await?;

    let pairs: Vec<_> = report
        .pairs
        .iter()
        .map(|pair| {
            let left_url = req
                .app
                .location(&format!("/books/{}/page/{}", pair.left.book_slug, pair.left.slug));
            let right_url = req.app.location(&format!(
                "/books/{}/page/{}",
                pair.right.book_slug, pair.right.slug
            ));
            json!({
                "left_id": pair.left.id,
                "left_name": pair.left.name,
                "left_book": pair.left.book_name,
                "left_chapter": pair.left.chapter_name,
                "left_url": left_url,
                "left_updated": pair.left.updated_at.as_deref().unwrap_or(""),
                "right_id": pair.right.id,
                "right_name": pair.right.name,
                "right_book": pair.right.book_name,
                "right_chapter": pair.right.chapter_name,
                "right_url": right_url,
                "right_updated": pair.right.updated_at.as_deref().unwrap_or(""),
                "similarity": format!("{:.4}", pair.similarity),
                "similarity_pct": format!("{:.1}%", pair.similarity * 100.0),
            })
        })
        .collect();

    let provider_label = if req.app.config.embeddings().is_enabled() {
        req.app.config.embeddings().provider().as_str()
    } else {
        "custom"
    };

    req.render(
        "settings.duplicates",
        json!({
            "page_title": "Near-duplicate pages",
            "enabled": true,
            "provider_label": provider_label,
            "model": provider.model(),
            "books": books,
            "thresholds": thresholds,
            "selected_book": book_id.map(|id| id.to_string()).unwrap_or_default(),
            "threshold": format!("{threshold:.2}"),
            "pairs": pairs,
            "scanned_pages": report.scanned_pages,
            "indexed_pages": report.indexed_pages,
            "total_visible_pages": report.total_visible_pages,
            "total_pairs": report.total_pairs,
            "truncated": report.truncated,
        }),
    )
    .await
}

async fn reindex(req: &mut WebRequest<'_>) -> Result<Response> {
    if req.app.embedding_provider().is_none() {
        req.flash(
            "warning",
            "Embeddings are disabled (EMBEDDINGS_PROVIDER=none). Configure an embeddings provider before reindexing.",
        );
        return Ok(req.redirect("/settings/duplicates"));
    }
    let _ = EmbeddingIndex::enqueue_all(&req.app.repo).await?;
    req.app.activity_queue.wake.notify_one();
    req.flash(
        "success",
        "Queued a background embedding reindex for published pages.",
    );
    Ok(req.redirect("/settings/duplicates"))
}
