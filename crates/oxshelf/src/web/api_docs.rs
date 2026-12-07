use super::{Failure, Response, Result, WebRequest, forbidden, method_not_allowed};
use axum::{
    http::{HeaderValue, Method, header},
    response::IntoResponse,
};
use oxshelf_core::{entities::SlugGenerator, permissions::Permission};
use serde_json::{Value, json};
use std::sync::LazyLock;

// BookStack v26.09.3 routes, controller doc blocks, validation rules and dev/api examples.
// Exports and imports are outside M3. All three docs responses use this same catalog.
static DOCS: LazyLock<Value> =
    LazyLock::new(
        || match serde_json::from_str(include_str!("api/admin/docs-v26.09.3.json")) {
            Ok(docs) => docs,
            Err(error) => unreachable!("invalid embedded API catalog: {error}"),
        },
    );

pub(super) fn docs() -> &'static Value {
    &DOCS
}

pub(super) fn dispatch(req: &WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    if !matches!(path, ["api"] | ["api", "docs"] | ["api", "docs", "download"]) {
        return None;
    }
    Some(serve(req, path))
}

fn serve(req: &WebRequest<'_>, path: &[&str]) -> Result<Response> {
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let actor = req.member()?;
    if !actor.has(Permission::AccessApi) {
        return Err(forbidden());
    }
    if path == ["api"] {
        return Ok(req.redirect("/api/docs"));
    }

    let app_name = req
        .ctx
        .settings
        .get("app-name")
        .and_then(Value::as_str)
        .unwrap_or("OxShelf");
    let config = &req.app.config;
    let data = json!({
        "page_title":"API Documentation",
        "app_name":app_name,
        "api_default_item_count":config.api_default_item_count(),
        "api_max_item_count":config.api_max_item_count(),
        "groups":groups(&req.ctx.base_url),
        "getting_started_sections":[
            {"id":"authentication","label":"Authentication"},
            {"id":"request-format","label":"Request Format"},
            {"id":"listing-endpoints","label":"Listing Endpoints"},
            {"id":"error-handling","label":"Error Handling"},
            {"id":"rate-limits","label":"Rate Limits"},
            {"id":"content-security","label":"Content Security"},
        ],
    });
    if path == ["api", "docs"] {
        return req.render("api-docs.index", data);
    }
    let render = |view, data| {
        req.app
            .views
            .render(view, data, &req.ctx)
            .map_err(|_| Failure::Internal)
    };
    let (body, ext) = if req.query.get("format") == Some("json") {
        let mut docs = docs().clone();
        docs["getting-started-guide"] = json!(render("api-docs.parts.getting-started", data)?);
        (docs.to_string(), "json")
    } else {
        (render("api-docs.download", data)?, "html")
    };
    let stem = SlugGenerator::slugify(&format!("{app_name}-api-docs"));
    let disposition = format!("attachment; filename={stem}.{ext}; filename*=UTF-8''{stem}.{ext}");
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|_| Failure::Internal)?,
    );
    Ok(response)
}

fn groups(base: &str) -> Vec<Value> {
    let order = [
        "docs",
        "pages",
        "chapters",
        "books",
        "shelves",
        "attachments",
        "audit-log",
        "comments",
        "content-permissions",
        "image-gallery",
        "recycle-bin",
        "roles",
        "search",
        "system",
        "tags",
        "users",
    ];
    order
        .into_iter()
        .filter_map(|name| {
            let mut endpoints = docs().get(name)?.as_array()?.clone();
            let model_description = endpoints.first()?.get("model_description")?.clone();
            for endpoint in &mut endpoints {
                let uri = endpoint["uri"].as_str().unwrap_or_default();
                let url = format!("{base}/{uri}");
                let linkable = !uri.contains('{')
                    && endpoint["controller_method_kebab"]
                        .as_str()
                        .is_some_and(|action| action.starts_with("list"));
                let paragraphs = json!(
                    endpoint["description"]
                        .as_str()
                        .unwrap_or_default()
                        .lines()
                        .collect::<Vec<_>>()
                );
                endpoint["linkable"] = json!(linkable);
                endpoint["url"] = json!(url);
                endpoint["paragraphs"] = paragraphs;
                endpoint["parameters_label"] = json!(if endpoint["method"] == "GET" {
                    "Query"
                } else {
                    "Body"
                });
            }
            Some(json!({"name":name,"endpoints":endpoints,"model_description":model_description}))
        })
        .collect()
}
