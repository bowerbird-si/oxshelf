//! Wave 5 end-to-end HTTP, OpenAPI 3.1 contract, Scalar strict-CSP browser,
//! signed webhook admin/OxWire delivery inspector, watch digest UI, and CLI integration tests
//! under a mounted subdirectory URL (`/kb`).

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use dom_query::Document;
use oxshelf::{Services, WebApp, cli};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    auth::UserContext,
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql},
    entities::ContainerInput,
    permissions::Permission,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    users::UserInput,
    webhooks::{DELIVERY_HEADER, SIGNATURE_HEADER, WebhookInput, WebhookRepo, verify_webhook_signature},
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tower::ServiceExt;

use crate::common::Result;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn page_input<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

struct AppHarness {
    app: Arc<WebApp>,
    router: Router,
    repo: Repository,
    admin: UserContext,
    cookie_name: String,
    sessions: FileSessions,
    app_url: String,
    allowed_ssr_hosts: String,
    _tmp: tempfile::TempDir,
}

impl AppHarness {
    fn make_config(app_url: &str, allowed_ssr_hosts: &str) -> Result<OxShelfConfig> {
        Ok(OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", app_url),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_TABLE_PREFIX", "w5_"),
            ("MAIL_DRIVER", "array"),
            ("MAIL_FROM", "noreply@wiki.example.test"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
            ("ALLOWED_SSR_HOSTS", allowed_ssr_hosts),
            ("OXSHELF_ALLOW_INTERNAL_SSR", "true"),
        ])?)
    }

    async fn sqlite(app_url: &str, allowed_ssr_hosts: &str) -> Result<(Self, DbPool, TablePrefix)> {
        let tmp = tempfile::tempdir()?;
        let db_url = format!("sqlite://{}/wave5.sqlite?mode=rwc", tmp.path().display());
        let pool = DbPool::connect(DbKind::Sqlite, &db_url, 4).await?;
        let prefix = TablePrefix::new("w5_")?;
        schema::migrate_db(&pool, &prefix).await?;
        let users = prefix.quoted_table(DbKind::Sqlite, "users");
        pool.acquire()
            .await?
            .execute(
                Sql::new(sqlx::AssertSqlSafe(format!(
                    "UPDATE {users} SET password=? WHERE id=1"
                )))
                .bind(bcrypt::hash("fixture-only password", 4)?.as_str()),
            )
            .await?;

        let config = Self::make_config(app_url, allowed_ssr_hosts)?;
        let root = tmp.path();
        let sessions = FileSessions::new(root.join("storage/framework/sessions"), Duration::from_secs(3600));
        let services = Services::load(&config, root).map_err(|e| e.to_string())?;

        let repo = Repository::new(pool.clone(), prefix.clone())
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex);
        let admin = repo.user_context(1).await?;
        let cookie_name = config.session_cookie_name().to_owned();

        let web = WebApp::new(config, repo.clone(), services, root)?;
        let app = Arc::new(web);
        let router = app.manual_queue_router();
        let harness = Self {
            app,
            router,
            repo,
            admin,
            cookie_name,
            sessions,
            app_url: app_url.to_owned(),
            allowed_ssr_hosts: allowed_ssr_hosts.to_owned(),
            _tmp: tmp,
        };
        harness.sign_in(1).await?;
        Ok((harness, pool, prefix))
    }

    async fn sign_in(&self, user: u32) -> Result {
        let actor = self
            .repo
            .session_user(user)
            .await?
            .ok_or("missing session user")?;
        self.sessions.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": CSRF,
                "user_id": user,
                "fingerprint": actor.session_fingerprint(CSRF.as_bytes()),
                "flash": {},
                "old": {},
                "errors": {},
            }))?,
        )?;
        Ok(())
    }

    async fn request(&self, req: Request<Body>) -> Result<Response<Body>> {
        Ok(self.router.clone().oneshot(req).await?)
    }

    async fn get(&self, path: &str) -> Result<(StatusCode, String)> {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name))
            .body(Body::empty())?;
        let resp = self.request(req).await?;
        let status = resp.status();
        let body = String::from_utf8(to_bytes(resp.into_body(), 8 * 1024 * 1024).await?.to_vec())?;
        Ok((status, body))
    }

    async fn post_form(&self, path: &str, pairs: &[(&str, &str)]) -> Result<(StatusCode, String)> {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        ser.append_pair("_token", CSRF);
        for &(k, v) in pairs {
            ser.append_pair(k, v);
        }
        let req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(ser.finish()))?;
        let resp = self.request(req).await?;
        let status = resp.status();
        let body = String::from_utf8(to_bytes(resp.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        Ok((status, body))
    }

    async fn wire_update(&self, components: Value) -> Result<(StatusCode, Value)> {
        let payload = serde_json::to_vec(&json!({
            "_token": CSRF,
            "components": components,
        }))?;
        let req = Request::builder()
            .method(Method::POST)
            .uri("/kb/wire/update")
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name))
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-Livewire", "true")
            .header("X-CSRF-TOKEN", CSRF)
            .body(Body::from(payload))?;
        let resp = self.request(req).await?;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await?;
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok((status, val))
    }

    async fn create_api_token(&self, user_id: u32, name: &str) -> Result<String> {
        let created = ApiTokenRepo::new(&self.repo)
            .create(&self.admin, user_id, name, None)
            .await?;
        Ok(format!("Token {}:{}", created.token.token_id, created.secret))
    }
}

fn assert_error_envelope(val: &Value, expected_code: u64, expect_validation: bool) {
    let err = val.get("error").and_then(Value::as_object);
    assert!(err.is_some(), "expected BookStack error envelope: {val}");
    let err = err.unwrap_or_else(|| unreachable!());
    assert_eq!(err.get("code").and_then(Value::as_u64), Some(expected_code));
    assert!(
        err.get("message")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    if expect_validation {
        assert!(
            err.get("validation")
                .and_then(Value::as_object)
                .is_some_and(|m| !m.is_empty()),
            "expected validation errors map: {val}"
        );
    }
}

fn extract_wire_snapshot(html: &str, component_name: &str) -> Result<String> {
    let doc = Document::from(html);
    for node in doc.select("[wire\\:snapshot]").iter() {
        if let Some(raw) = node.attr("wire:snapshot") {
            let s = raw.to_string();
            if let Ok(parsed) = serde_json::from_str::<Value>(&s)
                && parsed.pointer("/memo/name").and_then(Value::as_str) == Some(component_name)
            {
                return Ok(s);
            }
        }
    }
    Err(format!("missing wire:snapshot for component {component_name}").into())
}

#[tokio::test]
async fn openapi_31_contract_and_legacy_docs_compatibility() -> Result {
    let (h, _pool, _prefix) = AppHarness::sqlite("https://wiki.example.test/kb", "").await?;

    // Seed a book and published page for live contract checks.
    let book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Contract Book",
                ..Default::default()
            },
        )
        .await?;
    let page = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &page_input("Contract Page", "<h2>Overview</h2><p>Live contract body.</p>"),
        )
        .await?;

    // Create a member WITHOUT Permission::AccessApi.
    let no_api_role = h
        .repo
        .create_role(
            &h.admin,
            &RoleInput {
                name: "No API Role",
                description: "Cannot access API",
                permissions: &[Permission::BookViewAll, Permission::PageViewAll],
                ..Default::default()
            },
        )
        .await?;
    let no_api_user = h
        .repo
        .create_user(
            &h.admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane.noapi@example.test",
                password: Some("fixture-only-pass-12345"),
                role_ids: &[no_api_role.id],
            },
        )
        .await?;

    let token_header = h.create_api_token(1, "Contract Admin Token").await?;

    // 1. Legacy docs endpoints remain completely intact under /kb.
    let req = Request::builder()
        .method(Method::GET)
        .uri("/kb/api")
        .header(header::COOKIE, format!("{}={SESSION}", h.cookie_name))
        .body(Body::empty())?;
    let resp = h.request(req).await?;
    assert!(resp.status().is_redirection());
    assert_eq!(
        resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/kb/api/docs")
    );

    let (docs_status, docs_html) = h.get("/kb/api/docs").await?;
    assert_eq!(docs_status, StatusCode::OK);
    assert!(docs_html.contains("API Documentation"));

    let (dl_status, dl_body) = h.get("/kb/api/docs/download?format=json").await?;
    assert_eq!(dl_status, StatusCode::OK);
    let dl_json: Value = serde_json::from_str(&dl_body)?;
    assert!(dl_json.get("pages").is_some());

    let (legacy_status, legacy_body) = h.get("/kb/api/docs.json").await?;
    assert_eq!(legacy_status, StatusCode::OK);
    let legacy_catalog: Value = serde_json::from_str(&legacy_body)?;

    // 2. /kb/api/openapi.json auth, headers, method enforcement, and complete inventory.
    let unauth = h
        .request(
            Request::builder()
                .method(Method::GET)
                .uri("/kb/api/openapi.json")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let unauth_json: Value = serde_json::from_slice(&to_bytes(unauth.into_body(), 65536).await?)?;
    assert_error_envelope(&unauth_json, 401, false);

    // Non-GET on /api/openapi.json with token returns 405 Allow: GET, HEAD.
    let post_spec = h
        .request(
            Request::builder()
                .method(Method::POST)
                .uri("/kb/api/openapi.json")
                .header(header::AUTHORIZATION, &token_header)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(post_spec.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        post_spec
            .headers()
            .get(header::ALLOW)
            .and_then(|v| v.to_str().ok()),
        Some("GET, HEAD")
    );

    // Fetch OpenAPI 3.1 spec with API token.
    let spec_resp = h
        .request(
            Request::builder()
                .method(Method::GET)
                .uri("/kb/api/openapi.json")
                .header(header::AUTHORIZATION, &token_header)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(spec_resp.status(), StatusCode::OK);
    assert_eq!(
        spec_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let spec: Value = serde_json::from_slice(&to_bytes(spec_resp.into_body(), 4 * 1024 * 1024).await?)?;
    assert_eq!(spec.get("openapi").and_then(Value::as_str), Some("3.1.0"));
    assert_eq!(
        spec.pointer("/servers/0/url").and_then(Value::as_str),
        Some("https://wiki.example.test/kb")
    );
    assert!(spec.pointer("/components/securitySchemes/TokenAuth").is_some());
    assert!(
        spec.pointer("/components/securitySchemes/SessionCookie")
            .is_some()
    );
    assert!(spec.pointer("/components/schemas/ErrorEnvelope").is_some());
    assert!(spec.pointer("/components/schemas/PaginatedList").is_some());

    // Every single endpoint from legacy /api/docs.json must be documented in /api/openapi.json.
    let paths = spec
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("missing paths")?;
    let mut catalog_count = 0usize;
    for (_group, entries) in legacy_catalog.as_object().ok_or("catalog object")? {
        for ep in entries.as_array().ok_or("entries array")? {
            let uri = format!("/{}", ep["uri"].as_str().ok_or("uri")?);
            let method = ep["method"].as_str().ok_or("method")?.to_ascii_lowercase();
            assert!(
                paths
                    .get(&uri)
                    .and_then(Value::as_object)
                    .and_then(|item| item.get(&method))
                    .is_some(),
                "OpenAPI 3.1 spec missing catalog endpoint {method} {uri}"
            );
            catalog_count += 1;
        }
    }
    assert!(
        catalog_count >= 80,
        "expected >= 80 catalog endpoints, saw {catalog_count}"
    );
    assert!(paths.get("/api/openapi.json").is_some());
    assert!(paths.get("/api/reference").is_some());

    // Blocking #8 regression: dotted/wildcard validation rules must produce nested OpenAPI 3.1
    // schemas (never literal `"role_permissions.*.view"` top-level keys) and recognize `int`.
    let perm_schema = spec
        .pointer("/paths/~1api~1content-permissions~1{contentType}~1{contentId}/put/requestBody/content/application~1json/schema")
        .ok_or("missing content-permissions PUT schema")?;
    let perm_props = perm_schema["properties"]
        .as_object()
        .ok_or("missing content-permissions properties")?;
    assert!(
        !perm_props.keys().any(|key| key.contains('.')),
        "dotted validation paths must not appear as top-level properties: {perm_schema}"
    );
    assert_eq!(perm_props["owner_id"]["type"], "integer");
    assert_eq!(perm_props["role_permissions"]["type"], "array");
    assert_eq!(perm_props["role_permissions"]["items"]["type"], "object");
    assert_eq!(
        perm_props["role_permissions"]["items"]["properties"]["role_id"]["type"],
        "integer"
    );
    assert_eq!(
        perm_props["role_permissions"]["items"]["properties"]["view"]["type"],
        "boolean"
    );
    let item_req = perm_props["role_permissions"]["items"]["required"]
        .as_array()
        .ok_or("missing role_permissions item required list")?;
    assert!(item_req.iter().any(|v| v.as_str() == Some("role_id")));
    assert!(item_req.iter().any(|v| v.as_str() == Some("view")));
    assert_eq!(
        perm_props["fallback_permissions"]["type"],
        json!(["object", "null"])
    );
    assert_eq!(
        perm_props["fallback_permissions"]["properties"]["inheriting"]["type"],
        "boolean"
    );
    assert_eq!(
        perm_props["fallback_permissions"].pointer("/if/properties/inheriting/const"),
        Some(&json!(false))
    );
    let fb_then_req = perm_props["fallback_permissions"]
        .pointer("/then/required")
        .and_then(Value::as_array)
        .ok_or("missing fallback_permissions then.required")?;
    for flag in ["view", "create", "update", "delete"] {
        assert!(
            fb_then_req.iter().any(|v| v.as_str() == Some(flag)),
            "fallback_permissions.then.required must require {flag} when inheriting=false: {perm_schema}"
        );
    }
    assert_eq!(
        spec.pointer("/paths/~1api~1roles/post/requestBody/content/application~1json/schema/properties/permissions/items/type"),
        Some(&json!("string"))
    );
    assert_eq!(
        spec.pointer("/paths/~1api~1users/post/requestBody/content/application~1json/schema/properties/roles/items/type"),
        Some(&json!("integer"))
    );

    // Exercise live PUT /kb/api/content-permissions/book/{id} with the published nested schema.
    let perm_put_resp = h
        .request(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/kb/api/content-permissions/book/{}", book.entity.key.id))
                .header(header::AUTHORIZATION, &token_header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "owner_id": 1,
                        "role_permissions": [
                            {"role_id": 1, "view": true, "create": true, "update": true, "delete": true}
                        ],
                        "fallback_permissions": {
                            "inheriting": true
                        }
                    })
                    .to_string(),
                ))?,
        )
        .await?;
    assert_eq!(perm_put_resp.status(), StatusCode::OK);

    // GET /api/openapi.json with signed-in session cookie also works.
    let (cookie_spec_status, cookie_spec_body) = h.get("/kb/api/openapi.json").await?;
    assert_eq!(cookie_spec_status, StatusCode::OK);
    let cookie_spec: Value = serde_json::from_str(&cookie_spec_body)?;
    assert_eq!(cookie_spec["openapi"], "3.1.0");

    // 3. Live HTTP contract verification against the OpenAPI 3.1 schema:
    // (a) Paginated list response matches PaginatedList ({ data: [...], total: N }).
    let list_resp = h
        .request(
            Request::builder()
                .method(Method::GET)
                .uri("/kb/api/pages?count=2&offset=0")
                .header(header::AUTHORIZATION, &token_header)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value = serde_json::from_slice(&to_bytes(list_resp.into_body(), 1024 * 1024).await?)?;
    assert!(list_json["data"].is_array());
    assert!(list_json["total"].as_u64().is_some_and(|n| n >= 1));

    // (b) Validation error (422) matches ErrorEnvelope with `validation` field map.
    let invalid_resp = h
        .request(
            Request::builder()
                .method(Method::POST)
                .uri("/kb/api/pages")
                .header(header::AUTHORIZATION, &token_header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))?,
        )
        .await?;
    assert_eq!(invalid_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let invalid_json: Value = serde_json::from_slice(&to_bytes(invalid_resp.into_body(), 65536).await?)?;
    assert_error_envelope(&invalid_json, 422, true);

    // (c) Multipart attachment upload matches multipart/form-data documented in OpenAPI spec.
    assert!(
        spec.pointer("/paths/~1api~1attachments/post/requestBody/content/multipart~1form-data")
            .is_some(),
        "POST /api/attachments must declare multipart/form-data"
    );
    let boundary = "----OxShelfWave5Boundary";
    let multipart_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nContract Note\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"uploaded_to\"\r\n\r\n{}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nhello openapi contract\r\n\
         --{boundary}--\r\n",
        page.entity.key.id
    );
    let upload_resp = h
        .request(
            Request::builder()
                .method(Method::POST)
                .uri("/kb/api/attachments")
                .header(header::AUTHORIZATION, &token_header)
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(multipart_body))?,
        )
        .await?;
    assert_eq!(upload_resp.status(), StatusCode::OK);
    let upload_json: Value = serde_json::from_slice(&to_bytes(upload_resp.into_body(), 65536).await?)?;
    assert_eq!(upload_json["uploaded_to"].as_u64(), Some(page.entity.key.id));

    // (d) Binary & text exports match exact OpenAPI forced-download media type (`application/octet-stream`)
    //     and Content-Disposition filename extension.
    for (suffix, ext) in [
        ("html", ".html"),
        ("pdf", ".pdf"),
        ("markdown", ".md"),
        ("plaintext", ".txt"),
        ("zip", ".zip"),
    ] {
        let spec_path = format!("/api/pages/{{id}}/export/{suffix}");
        let declared_content = paths
            .get(&spec_path)
            .and_then(|p| p.pointer("/get/responses/200/content"))
            .and_then(Value::as_object)
            .ok_or_else(|| format!("missing 200 content for {spec_path}"))?;
        assert!(
            declared_content.contains_key("application/octet-stream"),
            "spec for {spec_path} missing application/octet-stream: {declared_content:?}"
        );
        let export_resp = h
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("/kb/api/pages/{}/export/{suffix}", page.entity.key.id))
                    .header(header::AUTHORIZATION, &token_header)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(export_resp.status(), StatusCode::OK, "export {suffix} failed");
        let actual_ct = export_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert_eq!(
            actual_ct, "application/octet-stream",
            "export {suffix} Content-Type {actual_ct:?} does not match spec"
        );
        let disposition = export_resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            disposition.contains("attachment;") && disposition.ends_with(ext),
            "export {suffix} Content-Disposition {disposition:?} missing {ext}"
        );
    }

    // (e) GET-only session cookie auth: GET /api/pages -> 200, POST /api/pages with cookie -> 403 ErrorEnvelope.
    let (cookie_get_status, _) = h.get("/kb/api/pages").await?;
    assert_eq!(cookie_get_status, StatusCode::OK);
    let cookie_post = h
        .request(
            Request::builder()
                .method(Method::POST)
                .uri("/kb/api/pages")
                .header(header::COOKIE, format!("{}={SESSION}", h.cookie_name))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"book_id":1,"name":"Cookie Post","html":"<p>nope</p>"}"#,
                ))?,
        )
        .await?;
    assert_eq!(cookie_post.status(), StatusCode::FORBIDDEN);
    let cookie_post_json: Value = serde_json::from_slice(&to_bytes(cookie_post.into_body(), 65536).await?)?;
    assert_error_envelope(&cookie_post_json, 403, false);

    // (f) Permission denial for member without AccessApi on /api/openapi.json & /api/reference.
    h.sign_in(no_api_user.id).await?;
    let (denied_spec_status, denied_spec_body) = h.get("/kb/api/openapi.json").await?;
    assert_eq!(denied_spec_status, StatusCode::FORBIDDEN);
    assert_error_envelope(&serde_json::from_str(&denied_spec_body)?, 403, false);
    let (denied_ref_status, _) = h.get("/kb/api/reference").await?;
    assert_eq!(denied_ref_status, StatusCode::FORBIDDEN);

    Ok(())
}

#[tokio::test]
async fn webhook_secret_ui_oxwire_inspector_and_digest_account_cli() -> Result {
    // Spin up a local loopback HTTP listener for real signed webhook delivery.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    type CapturedDelivery = (Vec<(String, String)>, Vec<u8>);
    let captured: Arc<Mutex<Vec<CapturedDelivery>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_task = Arc::clone(&captured);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let captured_inner = Arc::clone(&captured_task);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut headers = Vec::new();
                let mut content_len = 0usize;
                for line in head.split("\r\n").skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                        headers.push((k.trim().to_owned(), v.trim().to_owned()));
                    }
                }
                while buf.len().saturating_sub(header_end) < content_len {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = buf[header_end..header_end + content_len.min(buf.len() - header_end)].to_vec();
                captured_inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((headers, body));
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let (h, pool, prefix) = AppHarness::sqlite("https://wiki.example.test/kb", "http://127.0.0.1:*").await?;
    let endpoint = format!("http://127.0.0.1:{port}/hook");
    let webhook_id = WebhookRepo::new(&h.repo)
        .save(
            &h.admin,
            None,
            WebhookInput {
                name: "Admin UI Hook",
                endpoint: &endpoint,
                events: &["page_create"],
                active: true,
                timeout: 10,
            },
        )
        .await?;

    // 1. Generate secret via POST /kb/settings/webhooks/{id}/secret ->
    //    - NEVER written in plaintext to session files or reveal files on disk (Blocking #3);
    //    - Atomic cross-process one-time reveal: racing two independent WebApp instances sharing
    //      the same storage root reveals the secret to AT MOST ONE caller (exact count == 1).
    let (gen_status, _) = h
        .post_form(
            &format!("/kb/settings/webhooks/{webhook_id}/secret"),
            &[("action", "generate")],
        )
        .await?;
    assert_eq!(gen_status, StatusCode::FOUND);

    // Inspect session files on disk: must NEVER contain plaintext `oxwhsec_`.
    let session_dir = h._tmp.path().join("storage").join("framework").join("sessions");
    for entry in std::fs::read_dir(&session_dir)? {
        let content = std::fs::read_to_string(entry?.path())?;
        assert!(
            !content.contains("oxwhsec_"),
            "session file on disk must never contain plaintext webhook secret"
        );
    }
    // Inspect encrypted reveal directory: file exists and is encrypted (no plaintext `oxwhsec_`).
    let reveal_dir = h
        ._tmp
        .path()
        .join("storage")
        .join("framework")
        .join("webhook-reveals");
    let mut reveal_files = 0usize;
    for entry in std::fs::read_dir(&reveal_dir)? {
        let path = entry?.path();
        if path.is_file() {
            reveal_files += 1;
            let content = std::fs::read_to_string(&path)?;
            assert!(
                !content.contains("oxwhsec_"),
                "encrypted webhook reveal record must not contain plaintext secret"
            );
        }
    }
    assert_eq!(reveal_files, 1, "expected 1 encrypted reveal record on disk");

    // Spin up a second independent WebApp sharing the same root & DB to simulate a second worker
    // process (distinct in-process session locks), and race two concurrent GET requests!
    let peer_config = AppHarness::make_config(&h.app_url, &h.allowed_ssr_hosts)?;
    let peer_services = Services::load(&peer_config, h._tmp.path()).map_err(|e| e.to_string())?;
    let peer_repo = Repository::new(pool.clone(), prefix.clone())
        .with_auth_options(&peer_config)
        .with_domain_hook(SearchIndex);
    let peer_app = Arc::new(WebApp::new(peer_config, peer_repo, peer_services, h._tmp.path())?);
    let peer_router = peer_app.manual_queue_router();
    let get_uri = format!("/kb/settings/webhooks/{webhook_id}");
    let cookie_val = format!("{}={SESSION}", h.cookie_name);
    let req_a = Request::builder()
        .method(Method::GET)
        .uri(&get_uri)
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())?;
    let req_b = Request::builder()
        .method(Method::GET)
        .uri(&get_uri)
        .header(header::COOKIE, &cookie_val)
        .body(Body::empty())?;
    let (resp_a, resp_b) = tokio::join!(h.router.clone().oneshot(req_a), peer_router.oneshot(req_b));
    let resp_a = resp_a?;
    let resp_b = resp_b?;
    assert_eq!(resp_a.status(), StatusCode::OK);
    assert_eq!(resp_b.status(), StatusCode::OK);
    let html_a = String::from_utf8(to_bytes(resp_a.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
    let html_b = String::from_utf8(to_bytes(resp_b.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
    let secret_a = Document::from(html_a.as_str())
        .select("[data-webhook-secret-once='true'] code")
        .text()
        .to_string();
    let secret_b = Document::from(html_b.as_str())
        .select("[data-webhook-secret-once='true'] code")
        .text()
        .to_string();
    let revealed: Vec<String> = [secret_a, secret_b]
        .into_iter()
        .filter(|s| s.starts_with("oxwhsec_"))
        .collect();
    assert_eq!(
        revealed.len(),
        1,
        "concurrent cross-process GETs must reveal one-time signing secret to exactly ONE caller"
    );
    let once_secret = revealed[0].clone();

    // Third GET must NOT display the secret again!
    let (reload_status, reload_html) = h.get(&format!("/kb/settings/webhooks/{webhook_id}")).await?;
    assert_eq!(reload_status, StatusCode::OK);
    assert!(
        !reload_html.contains(&once_secret),
        "signing secret must never be shown again after one-time display"
    );

    // Superseded reveal regression: if a newer secret replaces the DB primary after a reveal
    // record was staged, GET must NOT display the superseded secret.
    let (gen2_status, _) = h
        .post_form(
            &format!("/kb/settings/webhooks/{webhook_id}/secret"),
            &[("action", "generate")],
        )
        .await?;
    assert_eq!(gen2_status, StatusCode::FOUND);
    let key_cfg = AppHarness::make_config(&h.app_url, &h.allowed_ssr_hosts)?;
    let app_key = key_cfg.app_key().ok_or("missing APP_KEY")?;
    let active_secret = WebhookRepo::new(&h.repo)
        .generate_secret(&h.admin, webhook_id, app_key)
        .await?;
    let (superseded_status, superseded_html) = h.get(&format!("/kb/settings/webhooks/{webhook_id}")).await?;
    assert_eq!(superseded_status, StatusCode::OK);
    let superseded_shown = Document::from(superseded_html.as_str())
        .select("[data-webhook-secret-once='true'] code")
        .text()
        .to_string();
    assert!(
        superseded_shown.is_empty(),
        "GET must not reveal a superseded secret after a newer key committed: {superseded_shown:?}"
    );
    // Keep using the active DB secret for the end-to-end signed webhook delivery check below!
    let once_secret = active_secret.to_string();

    // Update delivery options (opt-in excerpt + max_attempts=4).
    let (opt_status, _) = h
        .post_form(
            &format!("/kb/settings/webhooks/{webhook_id}/secret"),
            &[
                ("action", "options"),
                ("max_attempts", "4"),
                ("store_response_excerpt", "1"),
            ],
        )
        .await?;
    assert_eq!(opt_status, StatusCode::FOUND);

    // Trigger real signed delivery end-to-end through WebApp's HTTP API + ActivityDispatcher!
    let book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Webhook UI Book",
                ..Default::default()
            },
        )
        .await?;
    let api_token = h.create_api_token(1, "Webhook Trigger Token").await?;
    let create_resp = h
        .request(
            Request::builder()
                .method(Method::POST)
                .uri("/kb/api/pages")
                .header(header::AUTHORIZATION, &api_token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "book_id": book.entity.key.id,
                        "name": "Webhook Trigger Page",
                        "html": "<p>hello signed hook</p>"
                    })
                    .to_string(),
                ))?,
        )
        .await?;
    assert_eq!(create_resp.status(), StatusCode::OK);
    assert!(h.app.drain_jobs().await? >= 1);

    let received = captured.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(received.len(), 1, "expected 1 signed webhook HTTP delivery");
    let (headers, body) = &received[0];
    let sig = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(SIGNATURE_HEADER))
        .map(|(_, v)| v.as_str())
        .ok_or("missing X-OxShelf-Signature")?;
    let delivery_id = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(DELIVERY_HEADER))
        .map(|(_, v)| v.as_str())
        .ok_or("missing X-OxShelf-Delivery")?;
    assert!(verify_webhook_signature(
        sig,
        body,
        &once_secret,
        OffsetDateTime::now_utc().unix_timestamp(),
        300
    ));

    // Seed a failed delivery alongside the succeeded one so filter assertions prove both
    // inclusion of the selected status and exclusion of the opposite status.
    let failed_delivery_id = "01JFAILINGWEBHOOKDELIVERY000";
    let deliveries_table = prefix.quoted_table(DbKind::Sqlite, "oxshelf_webhook_deliveries");
    pool.acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "INSERT INTO {deliveries_table} (webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary) VALUES (?,?,?,?,?,?,?,?)"
            )))
            .bind(i64::from(webhook_id))
            .bind(failed_delivery_id)
            .bind("page_update")
            .bind(1i64)
            .bind("failed")
            .bind(502i64)
            .bind(42i64)
            .bind("upstream bad gateway"),
        )
        .await?;

    // Mount OxWire webhook-deliveries inspector on /kb/settings/webhooks/{id} and exercise filter + clear.
    let (ins_status, ins_html) = h.get(&format!("/kb/settings/webhooks/{webhook_id}")).await?;
    assert_eq!(ins_status, StatusCode::OK);
    assert!(ins_html.contains(delivery_id));
    assert!(ins_html.contains(failed_delivery_id));
    assert!(ins_html.contains("page_create"));
    let snapshot = extract_wire_snapshot(&ins_html, "webhook-deliveries")?;

    let (filter_status, filter_val) = h
        .wire_update(json!([{
            "snapshot": snapshot,
            "updates": {},
            "calls": [{"method": "set_status", "params": ["failed"]}]
        }]))
        .await?;
    assert_eq!(
        filter_status,
        StatusCode::OK,
        "wire_update failed: snapshot={snapshot} response={filter_val}"
    );
    let filtered_html = filter_val
        .pointer("/components/0/effects/html")
        .and_then(Value::as_str)
        .ok_or("missing rendered HTML from set_status('failed')")?;
    assert!(!filtered_html.is_empty());
    assert!(
        filtered_html.contains(failed_delivery_id),
        "filtering to failed must display the failed delivery"
    );
    assert!(
        !filtered_html.contains(delivery_id),
        "filtering to failed must hide succeeded delivery"
    );
    let failed_snap = filter_val
        .pointer("/components/0/snapshot")
        .and_then(Value::as_str)
        .ok_or("missing updated snapshot after failed filter")?
        .to_owned();

    let (ok_filter_status, ok_filter_val) = h
        .wire_update(json!([{
            "snapshot": failed_snap,
            "updates": {},
            "calls": [{"method": "set_status", "params": ["succeeded"]}]
        }]))
        .await?;
    assert_eq!(ok_filter_status, StatusCode::OK);
    let ok_filtered_html = ok_filter_val
        .pointer("/components/0/effects/html")
        .and_then(Value::as_str)
        .ok_or("missing rendered HTML from set_status('succeeded')")?;
    assert!(
        ok_filtered_html.contains(delivery_id) && !ok_filtered_html.contains(failed_delivery_id),
        "filtering to succeeded must show succeeded delivery and hide failed delivery"
    );
    let next_snap = ok_filter_val
        .pointer("/components/0/snapshot")
        .and_then(Value::as_str)
        .ok_or("missing updated snapshot")?
        .to_owned();

    let (clear_status, clear_val) = h
        .wire_update(json!([{
            "snapshot": next_snap,
            "updates": {},
            "calls": [{"method": "clear_history", "params": []}]
        }]))
        .await?;
    assert_eq!(clear_status, StatusCode::OK);
    let cleared_html = clear_val
        .pointer("/components/0/effects/html")
        .and_then(Value::as_str)
        .ok_or("missing rendered HTML from clear_history")?;
    assert!(cleared_html.contains("Cleared 2 delivery record(s)."));
    let persisted_after_clear: i64 = oxshelf_core::db::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {deliveries_table} WHERE webhook_id=?"
    )))
    .bind(webhook_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        persisted_after_clear, 0,
        "clear_history must remove all persisted delivery rows for this webhook"
    );

    // Non-admin lacking SettingsManage gets 403 on detail page, secret POST, AND OxWire update.
    // Mint a legitimately signed viewer snapshot while viewer briefly holds SettingsManage, then
    // revoke SettingsManage so the OxWire request passes session/MAC verification and hits the
    // component's authorization guard directly.
    let viewer_role = h
        .repo
        .create_role(
            &h.admin,
            &RoleInput {
                name: "Viewer Only",
                description: "Temporarily holds settings manage before revocation",
                permissions: &[
                    Permission::ReceiveNotifications,
                    Permission::PageViewAll,
                    Permission::SettingsManage,
                ],
                ..Default::default()
            },
        )
        .await?;
    let viewer = h
        .repo
        .create_user(
            &h.admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane.viewer@example.test",
                password: Some("fixture-only-pass-12345"),
                role_ids: &[viewer_role.id],
            },
        )
        .await?;
    h.sign_in(viewer.id).await?;
    let (viewer_page_before, viewer_html_before) =
        h.get(&format!("/kb/settings/webhooks/{webhook_id}")).await?;
    assert_eq!(viewer_page_before, StatusCode::OK);
    let viewer_snap = extract_wire_snapshot(&viewer_html_before, "webhook-deliveries")?;

    h.repo
        .update_role(
            &h.admin,
            viewer_role.id,
            &RoleInput {
                name: "Viewer Only",
                description: "No settings manage",
                permissions: &[Permission::ReceiveNotifications, Permission::PageViewAll],
                ..Default::default()
            },
        )
        .await?;

    let (forbid_page, _) = h.get(&format!("/kb/settings/webhooks/{webhook_id}")).await?;
    assert_eq!(forbid_page, StatusCode::FORBIDDEN);
    let (forbid_secret, _) = h
        .post_form(
            &format!("/kb/settings/webhooks/{webhook_id}/secret"),
            &[("action", "revoke")],
        )
        .await?;
    assert_eq!(forbid_secret, StatusCode::FORBIDDEN);
    let (forbid_wire, _) = h
        .wire_update(json!([{
            "snapshot": viewer_snap,
            "updates": {},
            "calls": [{"method": "clear_history", "params": []}]
        }]))
        .await?;
    assert_eq!(
        forbid_wire,
        StatusCode::FORBIDDEN,
        "non-admin must receive 403 on webhook-deliveries OxWire update"
    );

    // 2. /kb/my-account/notifications digest cadence form (legacy PUT compatible + new cadence).
    let (legacy_put, _) = h
        .post_form(
            "/kb/my-account/notifications",
            &[
                ("_method", "PUT"),
                ("preferences[own-page-changes]", "true"),
                ("preferences[own-page-comments]", "true"),
                ("preferences[comment-replies]", "true"),
                ("preferences[comment-mentions]", "true"),
            ],
        )
        .await?;
    assert_eq!(legacy_put, StatusCode::FOUND);

    let (hourly_put, _) = h
        .post_form(
            "/kb/my-account/notifications",
            &[
                ("_method", "PUT"),
                ("preferences[own-page-changes]", "true"),
                ("preferences[own-page-comments]", "true"),
                ("preferences[comment-replies]", "true"),
                ("preferences[comment-mentions]", "true"),
                ("digest_cadence", "hourly"),
            ],
        )
        .await?;
    assert_eq!(hourly_put, StatusCode::FOUND);

    let (notif_status, notif_html) = h.get("/kb/my-account/notifications").await?;
    assert_eq!(notif_status, StatusCode::OK);
    let notif_doc = Document::from(notif_html.as_str());
    let selected_cadence = notif_doc
        .select("#digest_cadence option[selected]")
        .attr("value")
        .map(|s| s.to_string());
    assert_eq!(selected_cadence.as_deref(), Some("hourly"));

    let (bad_cadence, _) = h
        .post_form(
            "/kb/my-account/notifications",
            &[
                ("_method", "PUT"),
                ("preferences[own-page-changes]", "true"),
                ("digest_cadence", "weekly"),
            ],
        )
        .await?;
    assert_eq!(bad_cadence, StatusCode::UNPROCESSABLE_ENTITY);

    // 3. CLI `notifications:send-digests --cadence=hourly --json`.
    let cli_config = AppHarness::make_config(&h.app_url, &h.allowed_ssr_hosts)?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run(
        &[
            "notifications:send-digests".into(),
            "--cadence=hourly".into(),
            "--json".into(),
        ],
        &cli_config,
        Path::new(ROOT),
        Some(&pool),
        &mut std::io::empty(),
        &mut out,
        &mut err,
    )
    .await?;
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
    let cli_json: Value = serde_json::from_slice(&out)?;
    assert_eq!(cli_json["cadence"], "hourly");
    assert_eq!(cli_json["delivery_failures"], 0);

    server.abort();
    Ok(())
}

fn find_chromium() -> Option<String> {
    std::env::var("CHROMIUM").ok().filter(|path| !path.is_empty())
}

#[tokio::test]
async fn scalar_reference_strict_csp_subpath_chromium() -> Result {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://127.0.0.1:{}/kb", addr.port());
    let (h, _pool, _prefix) = AppHarness::sqlite(&base_url, "").await?;

    // Unauthenticated guest redirects to /kb/login.
    let guest_ref = h
        .request(
            Request::builder()
                .method(Method::GET)
                .uri("/kb/api/reference")
                .body(Body::empty())?,
        )
        .await?;
    assert!(guest_ref.status().is_redirection());

    // Authorized member receives strict CSP HTML + self-hosted Scalar module & stylesheet.
    let auth_ref = h
        .request(
            Request::builder()
                .method(Method::GET)
                .uri("/kb/api/reference")
                .header(header::COOKIE, format!("{}={SESSION}", h.cookie_name))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(auth_ref.status(), StatusCode::OK);
    let csp = auth_ref
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert!(
        csp.contains("default-src 'none'"),
        "expected default-src 'none' on /api/reference under default config: {csp}"
    );
    assert!(
        csp.contains("connect-src 'self'"),
        "expected connect-src 'self' on /api/reference under default config: {csp}"
    );
    assert!(
        csp.contains("style-src 'self' 'nonce-"),
        "expected nonce-based style-src on /api/reference under default config: {csp}"
    );
    assert!(
        csp.contains("'strict-dynamic'"),
        "expected strict-dynamic CSP: {csp}"
    );
    assert!(
        !csp.contains("'unsafe-eval'"),
        "CSP must forbid unsafe-eval: {csp}"
    );
    assert!(
        !csp.contains("'unsafe-inline'"),
        "CSP must forbid unsafe-inline: {csp}"
    );
    let html = String::from_utf8(to_bytes(auth_ref.into_body(), 1024 * 1024).await?.to_vec())?;
    assert!(html.contains(r#"meta property="csp-nonce""#));
    assert!(html.contains(r#"data-spec-url="/kb/api/openapi.json""#));
    assert!(html.contains(r#"src="/kb/dist/scalar.js""#));
    assert!(html.contains(r#"href="/kb/dist/scalar.css""#));

    // Verify self-hosted Scalar assets serve cleanly under the subpath mount.
    for asset in ["/kb/dist/scalar.js", "/kb/dist/scalar.css"] {
        let resp = h
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(asset)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(resp.status(), StatusCode::OK, "expected 200 for {asset}");
    }

    let required = std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() == Ok("1")
        || std::env::var("OXSHELF_STRICT_CSP_TESTS").as_deref() == Ok("1");
    let browser = match find_chromium() {
        Some(path) => path,
        None if required => {
            return Err("CHROMIUM env var is required when Wave 5 browser tests are enabled".into());
        }
        None => return Ok(()),
    };

    let router = h.router.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let fixtures = json!({
        "base_url": base_url,
        "cookie_name": h.cookie_name,
        "session_id": SESSION,
    });
    let mut child = tokio::process::Command::new("node")
        .current_dir(ROOT)
        .env("CHROMIUM", &browser)
        .arg("scripts/test-wave5-scalar-browser.mjs")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing stdin")?
        .write_all(&serde_json::to_vec(&fixtures)?)
        .await?;
    let output = child.wait_with_output().await?;
    server.abort();
    print!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "Wave 5 Scalar strict-CSP Chromium check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
