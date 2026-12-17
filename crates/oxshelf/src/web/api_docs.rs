use super::{Failure, Response, Result, WebRequest, forbidden};
use axum::{
    http::{HeaderValue, header},
    response::IntoResponse,
};
use oxshelf_core::{entities::SlugGenerator, permissions::Permission};
use serde_json::{Value, json};
use std::sync::LazyLock;

// BookStack v26.09.3 routes, controller doc blocks, validation rules and dev/api examples.
// All three documentation responses use the same catalog.
static DOCS: LazyLock<Value> =
    LazyLock::new(
        || match serde_json::from_str(include_str!("api/admin/docs-v26.09.3.json")) {
            Ok(docs) => docs,
            Err(error) => unreachable!("invalid embedded API catalog: {error}"),
        },
    );

pub(super) fn docs(config: &oxshelf_core::config::OxShelfConfig) -> Value {
    let mut docs = DOCS.clone();
    if let Some(rule) = docs.pointer_mut("/imports/1/body_params/file/2") {
        *rule = json!(format!(
            "max:{}",
            config.file_upload_limit_bytes() / (1024 * 1024) * 1000
        ));
    }
    docs
}

pub(super) fn matches_route(path: &[&str]) -> bool {
    matches!(
        path,
        ["api"] | ["api", "docs"] | ["api", "docs", "download"] | ["api", "reference"]
    )
}

pub(super) async fn dispatch(req: &WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    if !matches_route(path) {
        return None;
    }
    Some(serve(req, path).await)
}

async fn serve(req: &WebRequest<'_>, path: &[&str]) -> Result<Response> {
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
    if path == ["api", "reference"] {
        let mut response = req
            .render(
                "api-docs.reference",
                json!({
                    "page_title": "API Reference",
                    "app_name": app_name,
                    "base_url": req.ctx.base_url,
                }),
            )
            .await?;
        let nonce = &req.ctx.csp_nonce;
        let policy = format!(
            "default-src 'none'; script-src 'nonce-{nonce}' 'strict-dynamic'; style-src 'self' 'nonce-{nonce}'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'self'; base-uri 'self'; object-src 'none'; form-action 'self'"
        );
        if let Ok(value) = HeaderValue::from_str(&policy) {
            response
                .headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, value);
        }
        return Ok(response);
    }
    let config = &req.app.config;
    let catalog = docs(config);
    let data = json!({
        "page_title":"API Documentation",
        "app_name":app_name,
        "api_default_item_count":config.api_default_item_count(),
        "api_max_item_count":config.api_max_item_count(),
        "groups":groups(&req.ctx.base_url, &catalog),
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
        return req.render("api-docs.index", data).await;
    }
    let render = |view, data| {
        req.app
            .views
            .render(view, data, &req.ctx)
            .map_err(|_| Failure::Internal)
    };
    let (body, ext) = if req.query.get("format") == Some("json") {
        let mut docs = catalog;
        docs["getting-started-guide"] = json!(render("api-docs.parts.getting-started", data)?);
        (docs.to_string(), "json")
    } else {
        (render("api-docs.download", data)?, "html")
    };
    let stem = SlugGenerator::slugify(&format!("{app_name}-api-docs"));
    let disposition = format!("attachment; filename*=UTF-8''{stem}.{ext}");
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

fn groups(base: &str, catalog: &Value) -> Vec<Value> {
    catalog
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, rows)| {
            let mut endpoints = rows.as_array()?.clone();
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
