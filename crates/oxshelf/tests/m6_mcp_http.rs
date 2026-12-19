//! OAuth consent and MCP Streamable HTTP interoperability against live MariaDB/MySQL.

use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::common::{Fixture, Result, live};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use laravel_rust_mcp_oauth::fetch::{Documents, FakeDocuments, FetchError};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::FileSessions;
use oxshelf_core::{
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql},
    repository::Repository,
    schema::{self, TablePrefix},
};
use reqwest::{Client, Method, Response, StatusCode, header};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::AssertSqlSafe;
use tokio::{
    net::TcpListener,
    sync::{Mutex, Notify},
    task::JoinHandle,
};
use url::Url;

const EMAIL: &str = "admin@example.invalid";
const PASS: &str = "test-password";
const KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CALLBACK: &str = "http://127.0.0.1:8123/callback";
const AGENT: &str = "https://agent.example.test/client.json";

#[derive(Default)]
struct FetchPause {
    started: Notify,
    resume: Notify,
}

#[derive(Default)]
struct TestDocuments {
    responses: FakeDocuments,
    fetches: AtomicUsize,
    pause: Mutex<Option<Arc<FetchPause>>>,
}

impl TestDocuments {
    fn insert(&self, url: &str, response: std::result::Result<Vec<u8>, FetchError>) {
        self.responses.insert(url, response);
    }
}

impl Documents for TestDocuments {
    async fn get(&self, url: &str) -> std::result::Result<Vec<u8>, FetchError> {
        self.fetches.fetch_add(1, Ordering::Relaxed);
        let pause = self.pause.lock().await.take();
        if let Some(pause) = pause {
            pause.started.notify_one();
            pause.resume.notified().await;
        }
        self.responses.get(url).await
    }
}

struct Server {
    http: Client,
    origin: String,
    base: String,
    mount: String,
    documents: Arc<TestDocuments>,
    worker: JoinHandle<std::io::Result<()>>,
    _sessions: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Server {
    async fn start(f: &Fixture, mount: &str, extra: &[(&str, &str)]) -> Result<Self> {
        f.install_oxshelf().await?;
        set_password(f, 1, EMAIL).await?;
        Self::start_with_repository(f.repo.clone(), mount, extra).await
    }

    async fn start_with_repository(repo: Repository, mount: &str, extra: &[(&str, &str)]) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let base = format!("{origin}{mount}");
        let mut pairs = vec![
            ("APP_URL", base.as_str()),
            ("APP_ENV", "testing"),
            ("APP_KEY", KEY),
            ("BCRYPT_ROUNDS", "4"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
        ];
        pairs.extend_from_slice(extra);
        let config = OxShelfConfig::from_pairs(pairs)?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let sessions = tempfile::tempdir()?;
        services.sessions = Box::new(FileSessions::new(sessions.path(), Duration::from_secs(3600)));
        let documents = Arc::new(TestDocuments::default());
        let app = WebApp::new(config, repo, services, root)?.with_mcp_documents(documents.clone());
        let router = web_router(app);
        let worker = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            http,
            origin,
            base,
            mount: mount.to_owned(),
            documents,
            worker,
            _sessions: sessions,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn browser(&self) -> Browser<'_> {
        Browser {
            server: self,
            cookie: None,
        }
    }

    fn document(&self, id: &str, name: &str, callback: &str) {
        self.documents.insert(
            id,
            Ok(json!({
                "client_id":id, "client_name":name, "redirect_uris":[callback],
                "token_endpoint_auth_method":"none",
            })
            .to_string()
            .into_bytes()),
        );
    }

    async fn register(&self, name: &str, callback: &str) -> Result<String> {
        let reply = self
            .http
            .post(self.url("/oauth/register"))
            .json(&json!({
                "client_name": name,"redirect_uris":[callback],"token_endpoint_auth_method":"none",
                "grant_types":["authorization_code","refresh_token"],"response_types":["code"],
            }))
            .send()
            .await?;
        assert_eq!(reply.status(), StatusCode::CREATED);
        assert_stateless(&reply);
        Ok(string(&reply.json::<Value>().await?, "client_id")?.to_owned())
    }

    fn authorize(&self, client: &str, callback: &str, scope: Option<&str>) -> Result<Url> {
        let mut url = Url::parse(&self.url("/oauth/authorize"))?;
        url.query_pairs_mut()
            .extend_pairs([
                ("client_id", client),
                ("redirect_uri", callback),
                ("response_type", "code"),
                ("state", "round trip + &"),
                ("resource", &self.url("/mcp")),
                ("code_challenge_method", "S256"),
                (
                    "code_challenge",
                    &URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER)),
                ),
            ])
            .extend_pairs(scope.map(|s| ("scope", s)));
        Ok(url)
    }

    async fn exchange(&self, client: &str, callback: &str, code: &str) -> Result<Response> {
        self.form(
            "/oauth/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", client),
                ("redirect_uri", callback),
                ("code_verifier", VERIFIER),
                ("resource", &self.url("/mcp")),
            ],
        )
        .await
    }

    async fn refresh(&self, client: &str, token: &str, scope: Option<&str>) -> Result<Response> {
        let mut fields = vec![
            ("grant_type", "refresh_token"),
            ("client_id", client),
            ("refresh_token", token),
        ];
        fields.extend(scope.map(|s| ("scope", s)));
        self.form("/oauth/token", &fields).await
    }

    async fn form(&self, path: &str, fields: &[(&str, &str)]) -> Result<Response> {
        let reply = self.http.post(self.url(path)).form(fields).send().await?;
        assert_stateless(&reply);
        Ok(reply)
    }

    async fn rpc(&self, token: Option<&str>, method: &str, params: Value) -> Result<Response> {
        let post = self
            .http
            .post(self.url("/mcp"))
            .header(header::ACCEPT, "application/json, text/event-stream");
        let post = match token {
            Some(value) => post.bearer_auth(value),
            None => post,
        };
        let reply = post
            .json(&json!({"jsonrpc":"2.0","id":9,"method":method,"params":params}))
            .send()
            .await?;
        assert_stateless(&reply);
        Ok(reply)
    }

    async fn tool(&self, token: &str, name: &str, args: Value) -> Result<Value> {
        let response = self
            .rpc(Some(token), "tools/call", json!({"name":name,"arguments":args}))
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let value: Value = response.json().await?;
        assert_eq!(value["id"], 9);
        let structured = &value["result"]["structuredContent"];
        assert!(structured.is_object(), "{name}: {value}");
        let text = string(&value["result"]["content"][0], "text")?;
        assert_eq!(serde_json::from_str::<Value>(text)?, *structured);
        Ok(structured.clone())
    }
}

struct Browser<'a> {
    server: &'a Server,
    cookie: Option<String>,
}

impl Browser<'_> {
    async fn request(&mut self, method: Method, url: &str, fields: &[(&str, &str)]) -> Result<Response> {
        let url = Url::parse(&self.server.origin)?.join(url)?;
        let mut request = self.server.http.request(method.clone(), url);
        if let Some(cookie) = &self.cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if method == Method::POST {
            request = request.form(fields);
        }
        let response = request.send().await?;
        if let Some(cookie) = response.headers().get(header::SET_COOKIE) {
            self.cookie = cookie.to_str()?.split(';').next().map(str::to_owned);
        }
        Ok(response)
    }

    async fn get(&mut self, url: &str) -> Result<Response> {
        self.request(Method::GET, url, &[]).await
    }

    async fn post(&mut self, url: &str, fields: &[(&str, &str)]) -> Result<Response> {
        self.request(Method::POST, url, fields).await
    }

    async fn login(&mut self, email: &str) -> Result<Response> {
        let path = self.server.url("/login");
        let token = self.get(&path).await?.text().await?;
        self.post(
            &path,
            &[("_token", csrf(&token)?), ("email", email), ("password", PASS)],
        )
        .await
    }

    async fn approve(&mut self, pending: &str) -> Result<Url> {
        let page = self.get(pending).await?;
        assert_approval(&page, "same-origin");
        assert_eq!(page.status(), StatusCode::OK);
        let html = page.text().await?;
        let props = crate::inertia_test::parse_props(&html).ok_or("expected Inertia Mcp/Approve props")?;
        assert_eq!(
            props["can_approve"].as_bool(),
            Some(true),
            "signed-in account cannot approve"
        );
        let result = self.post(pending, &approve_fields(&html)?).await?;
        assert_approval(&result, "no-referrer");
        Ok(Url::parse(location(&result)?)?)
    }
}

async fn set_password(f: &Fixture, id: u32, email: &str) -> Result {
    let table = f.table("users");
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE {table} SET email=?,password=?,email_confirmed=1 WHERE id=?"
    )))
    .bind(email)
    .bind(bcrypt::hash(PASS, 4)?)
    .bind(id)
    .execute(&f.pool)
    .await?;
    Ok(())
}

fn csrf(html: &str) -> Result<&str> {
    crate::inertia_test::extract_csrf(html).ok_or_else(|| "missing CSRF input".into())
}

fn approve_fields(html: &str) -> Result<[(&str, &str); 3]> {
    let nonce = html
        .split_once("name=\"consent_nonce\" value=\"")
        .or_else(|| html.split_once("\"consent_nonce\":\""))
        .and_then(|(_, value)| value.split_once('"'))
        .map(|(nonce, _)| nonce)
        .ok_or("missing consent nonce")?;
    Ok([
        ("_token", csrf(html)?),
        ("consent_nonce", nonce),
        ("decision", "approve"),
    ])
}

fn location(response: &Response) -> Result<&str> {
    assert_eq!(response.status(), StatusCode::FOUND);
    Ok(response
        .headers()
        .get(header::LOCATION)
        .ok_or("missing redirect")?
        .to_str()?)
}

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key].as_str().ok_or_else(|| format!("missing {key}").into())
}

fn number(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .ok_or_else(|| format!("missing {key} in {value}").into())
}

fn param(url: &Url, key: &str) -> Result<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .ok_or_else(|| format!("missing callback parameter {key}").into())
}

fn assert_stateless(reply: &Response) {
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!reply.headers().contains_key(header::SET_COOKIE));
}

fn assert_approval(reply: &Response, referrer: &str) {
    assert!(
        reply.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .is_ok_and(|s| s.contains("frame-ancestors 'none'"))
    );
    assert_eq!(reply.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(reply.headers()[header::REFERRER_POLICY], referrer);
}

async fn authorize_code(
    server: &Server,
    browser: &mut Browser<'_>,
    client: &str,
    callback: &str,
    scope: Option<&str>,
) -> Result<String> {
    let response = server
        .http
        .get(server.authorize(client, callback, scope)?)
        .send()
        .await?;
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert_approval(&response, "same-origin");
    let pending = location(&response)?;
    assert!(pending.starts_with(&format!("{}/oauth/approve/", server.mount)));
    let result = browser.approve(pending).await?;
    assert_eq!(param(&result, "state")?, "round trip + &");
    assert_eq!(param(&result, "iss")?, server.base);
    let code = param(&result, "code")?;
    assert!(code.starts_with("oxshelf_ac_"));
    Ok(code)
}

async fn tokens(
    server: &Server,
    browser: &mut Browser<'_>,
    client: &str,
    callback: &str,
    scope: Option<&str>,
) -> Result<Value> {
    let code = authorize_code(server, browser, client, callback, scope).await?;
    let response = server.exchange(client, callback, &code).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let tokens: Value = response.json().await?;
    assert!(string(&tokens, "access_token")?.starts_with("oxshelf_at_"));
    Ok(tokens)
}

#[tokio::test]
async fn oauth_and_mcp_sdk_interoperate_at_root() -> Result {
    live(|f| async move {
        sdk(&f, "", false).await?;
        sdk(&f, "", true).await
    })
    .await
}

#[tokio::test]
async fn oauth_and_mcp_sdk_interoperate_under_mount() -> Result {
    live(|f| async move {
        sdk(&f, "/wiki", false).await?;
        sdk(&f, "/wiki", true).await
    })
    .await
}

async fn sdk(f: &Fixture, mount: &str, cimd: bool) -> Result {
    use rmcp::{
        ServiceExt,
        model::CallToolRequestParams,
        transport::{
            StreamableHttpClientTransport,
            auth::{
                AuthClient, AuthorizationManager, AuthorizationMetadataSource, AuthorizationRequest,
                AuthorizationSession,
            },
            streamable_http_client::StreamableHttpClientTransportConfig,
        },
    };
    let server = Server::start(f, mount, &[]).await?;
    let mut browser = server.browser();
    assert_eq!(browser.login(EMAIL).await?.status(), StatusCode::FOUND);
    let resource = server.url("/mcp");
    let unauthorized = server.rpc(None, "ping", json!({})).await?;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let challenge = unauthorized.headers()[header::WWW_AUTHENTICATE].to_str()?;
    assert!(challenge.contains(r#"scope="mcp:read offline_access""#));
    assert!(!challenge.contains("mcp:write"));
    assert!(!challenge.contains("mcp:delete"));

    let expected_metadata_path = format!("/.well-known/oauth-protected-resource{mount}/mcp");
    assert!(challenge.contains(&expected_metadata_path));
    let metadata = server
        .http
        .get(format!("{}{expected_metadata_path}", server.origin))
        .header(header::HOST, "not-the-configured-host.example")
        .send()
        .await?;
    assert_stateless(&metadata);
    assert_eq!(metadata.json::<Value>().await?["resource"], resource);
    let authorization_metadata = server
        .http
        .get(format!(
            "{}/.well-known/oauth-authorization-server{mount}",
            server.origin
        ))
        .send()
        .await?;
    assert_stateless(&authorization_metadata);
    assert_eq!(
        authorization_metadata.json::<Value>().await?["issuer"],
        server.base
    );
    if mount.is_empty() {
        let root = server
            .http
            .get(server.url("/.well-known/oauth-protected-resource"))
            .send()
            .await?;
        assert_eq!(root.status(), StatusCode::OK);
        assert_stateless(&root);
    }

    let mut manager = AuthorizationManager::new(&resource).await?;
    let metadata = manager.resolve_metadata_from_challenge(Some(challenge)).await?;
    assert_eq!(
        metadata.source,
        AuthorizationMetadataSource::ProtectedResourceMetadata
    );
    assert_eq!(metadata.metadata.issuer.as_deref(), Some(server.base.as_str()));
    manager.set_metadata(metadata.metadata);
    let mut request = AuthorizationRequest::new(CALLBACK)
        .with_client_name("Example client")
        .with_application_type("native")
        .with_scopes(["mcp:read", "offline_access"]);
    if cimd {
        server.document(AGENT, "Example client", CALLBACK);
        request = request.with_client_metadata_url(AGENT);
    }
    let session = AuthorizationSession::new(manager, request)
        .await
        .map_err(|(_, error)| error)?;
    let authorization = Url::parse(session.get_authorization_url())?;
    let client_id = param(&authorization, "client_id")?;
    if cimd {
        assert_eq!(client_id, AGENT);
    } else {
        assert!(client_id.starts_with("oxshelf_c_"));
    }
    let pending = server.http.get(authorization).send().await?;
    let callback = browser.approve(location(&pending)?).await?;
    assert_eq!(param(&callback, "iss")?, server.base);
    session.handle_callback_url(callback.as_str()).await?;

    let auth = AuthClient::new(server.http.clone(), session.auth_manager);
    let transport = StreamableHttpClientTransport::with_client(
        auth.clone(),
        StreamableHttpClientTransportConfig::with_uri(resource),
    );
    let client = ().serve(transport).await?;
    let tools = client.list_all_tools().await?;
    assert_eq!(tools.len(), 13);
    assert!(tools.iter().any(|tool| tool.name == "get_page"));
    assert!(!tools.iter().any(|tool| tool.name == "update_page"));
    let result = client.call_tool(CallToolRequestParams::new("list_books")).await?;
    assert!(result.structured_content.is_some());
    let before = auth.get_access_token().await?;
    auth.auth_manager.lock().await.refresh_token().await?;
    let after = auth.get_access_token().await?;
    assert_ne!(before, after);
    assert!(
        client
            .call_tool(CallToolRequestParams::new("list_books"))
            .await?
            .structured_content
            .is_some()
    );
    client.cancel().await?;

    let revoke = server
        .form("/oauth/revoke", &[("client_id", &client_id), ("token", &after)])
        .await?;
    assert_eq!(revoke.status(), StatusCode::OK);
    assert_eq!(
        server.rpc(Some(&after), "ping", json!({})).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
async fn wire_tools_write_restore_and_delete_with_durable_attribution() -> Result {
    live(|f| async move {
        let s = Server::start(&f, "/wiki", &[]).await?;
        let mut b = s.browser();
        assert_eq!(b.login(EMAIL).await?.status(), StatusCode::FOUND);
        let id = s.register("Notes <sync>", CALLBACK).await?;
        let full = tokens(&s, &mut b, &id, CALLBACK, Some("mcp:read mcp:write mcp:delete offline_access")).await?;
        let access = string(&full, "access_token")?;
        assert!(string(&full, "refresh_token")?.starts_with("oxshelf_rt_"));

        let init = s.rpc(Some(access), "initialize", json!({
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"client","version":"1"}
        })).await?;
        assert_eq!(init.json::<Value>().await?["result"]["protocolVersion"], "2025-11-25");
        let notification = s.http.post(s.url("/mcp")).bearer_auth(access).json(&json!({
            "jsonrpc":"2.0","method":"notifications/initialized"
        })).send().await?;
        assert_eq!(notification.status(), StatusCode::ACCEPTED);
        assert!(notification.bytes().await?.is_empty());
        let schema = s.rpc(Some(access),"tools/list",json!({})).await?.json::<Value>().await?;
        let tools = schema["result"]["tools"].as_array().ok_or("no tool list")?;
        assert_eq!(tools.len(), 30);
        let update_schema = tools.iter().find(|t| t["name"] == "update_page").ok_or("missing update tool")?;
        assert_eq!(update_schema["inputSchema"]["required"], json!(["id","expected_revision_count"]));

        let shelf = number(&s.tool(access,"create_shelf",json!({"name":"Collection"})).await?,"id")?;
        let book = number(&s.tool(access,"create_book",json!({"name":"Handbook"})).await?,"id")?;
        let chapter = number(&s.tool(access,"create_chapter",json!({"name":"Procedures","book_id":book})).await?,"id")?;
        for (kind, id) in [("shelf", shelf), ("book", book), ("chapter", chapter)] {
            let update = s.tool(access,&format!("update_{kind}"),json!({"id":id,"description_html":"<p>Edited</p>"})).await?;
            assert_eq!(update["id"], id);
            let row = s.tool(access,&format!("get_{kind}"),json!({"id":id})).await?;
            assert_eq!(row["description_html"], "<p>Edited</p>");
        }
        for (kind, id) in [("shelves", shelf), ("books", book), ("chapters", chapter)] {
            let listed = s.tool(access,&format!("list_{kind}"),json!({"limit":1000})).await?;
            assert_eq!(listed["items"][0]["id"], id);
        }

        let page = s.tool(access,"create_page",json!({
            "chapter_id":chapter,"name":"Fixture Atlas","markdown":"# Fixture Atlas\n\nHello."
        })).await?;
        let page_id = number(&page, "id")?;
        let first = number(&page,"revision_count")?;
        let listed = s.tool(access,"list_pages",json!({"chapter_id":chapter})).await?;
        assert_eq!(listed["items"][0]["id"], page_id);
        let found = s.tool(access,"search_wiki",json!({"query":"Atlas","limit":1})).await?;
        assert_eq!(found["items"][0]["id"], page_id);

        let invalid = s.tool(access,"update_page",json!({"id":page_id,"html":"<p>no version</p>"})).await?;
        assert_eq!(invalid["error"],"invalid_arguments");
        let updated = s.tool(access,"update_page",json!({
            "id":page_id,"expected_revision_count":first,"html":"<p>New text.</p>","summary":"by Claude on behalf of Jane"
        })).await?;
        let current = number(&updated,"revision_count")?;
        assert!(current > first);
        let stale = s.tool(access,"update_page",json!({
            "id":page_id,"expected_revision_count":first,"html":"<p>Stale text.</p>"
        })).await?;
        assert_eq!(stale["error"], "revision_conflict");
        assert_eq!(stale["current_revision_count"], current);
        assert_eq!(stale["updated_at"],updated["updated_at"]);
        let live_page = s.tool(access,"get_page",json!({"id":page_id})).await?;
        assert_eq!(live_page["html"],"<p>New text.</p>");
        let history = s.tool(access,"list_page_revisions",json!({"page_id":page_id})).await?;
        let newest = number(&history["items"][0],"id")?;
        let older = number(&history["items"][1],"id")?;
        let revision = s.tool(access,"get_page_revision",json!({"page_id":page_id,"revision_id":newest})).await?;
        let label = string(&revision["mcp_attribution"], "label")?;
        assert!(label.contains("unverified, claimed 'Notes <sync>'"));
        assert!(!label.contains("Claude"));
        let stale_restore = s.tool(access,"restore_page_revision",json!({
            "page_id":page_id,"revision_id":older,"expected_revision_count":first
        })).await?;
        assert_eq!(stale_restore["error"],"revision_conflict");
        let restored = s.tool(access,"restore_page_revision",json!({
            "page_id":page_id,"revision_id":older,"expected_revision_count":current
        })).await?;
        assert!(number(&restored,"revision_count")? > current);
        assert!(string(&restored,"markdown")?.contains("# Fixture Atlas"));

        let comment = number(&s.tool(access,"create_comment",json!({"page_id":page_id,"html":"<p>A note</p>"})).await?,"id")?;
        assert_eq!(s.tool(access,"list_comments",json!({"page_id":page_id})).await?["items"][0]["id"],comment);
        assert_eq!(s.tool(access,"update_comment",json!({"id":comment,"html":"<p>Changed</p>"})).await?["html"],"<p>Changed</p>");
        let tags = json!([{"name":"Team","value":"Content"}]);
        assert_eq!(s.tool(access,"update_entity_tags",json!({"id":page_id,"entity_type":"page","tags":tags})).await?["tags"],tags);
        assert_eq!(s.tool(access,"list_tags",json!({"name":"Team"})).await?["items"][0]["value"],"Content");

        let connections = b.get(&s.url("/my-account/auth")).await?.text().await?;
        let conn_props = crate::inertia_test::parse_props(&connections).ok_or("expected Inertia Account/Auth props")?;
        assert!(
            conn_props["mcp_connections"]
                .as_array()
                .is_some_and(|list| list.iter().any(|c| {
                    c["label"]
                        .as_str()
                        .is_some_and(|label| label.contains("Notes <sync>"))
                })),
            "expected Notes <sync> in mcp_connections prop"
        );
        assert!(!connections.contains("<sync>"));
        let grant = f.repo.mcp_oauth().connections(1).await?.into_iter().next().ok_or("missing grant")?.grant;
        let revoke = s.url(&format!("/my-account/mcp-connections/{}/revoke",grant.id));
        assert_eq!(b.post(&revoke,&[]).await?.status().as_u16(),419);
        assert_eq!(b.post(&revoke,&[("_token",csrf(&connections)?)]).await?.status(),StatusCode::FOUND);
        assert_eq!(s.rpc(Some(access),"ping",json!({})).await?.status(),StatusCode::UNAUTHORIZED);

        let path = s.url(&format!("/books/handbook/page/{}/revisions",string(&page,"slug")?));
        let html = b.get(&path).await?.text().await?;
        let rev_props = crate::inertia_test::parse_props(&html).ok_or("expected Inertia PageRevisions props")?;
        assert!(
            rev_props["revisions"]
                .to_string()
                .contains("unverified, claimed 'Notes <sync>'"),
            "expected attribution label in revisions prop"
        );
        assert!(!html.contains("<sync>"));
        let retained = f.repo.revision_attribution(u32::try_from(newest)?).await?.ok_or("missing attribution after revoke")?;
        assert_eq!(retained.client_id,id);
        let activity = f.table("mcp_activity_attributions");
        let attributed: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {activity} WHERE client_id=?")))
            .bind(&id).fetch_one(&f.pool).await?;
        assert!(attributed >= 10);
        let again = tokens(&s,&mut b,&id,CALLBACK,Some("mcp:read mcp:delete")).await?;
        let access = string(&again,"access_token")?;
        for (kind, id) in [("comment",comment),("page",page_id),("chapter",chapter),("book",book),("shelf",shelf)] {
            let deleted = s.tool(access,&format!("delete_{kind}"),json!({"id":id})).await?;
            assert_eq!(deleted["deleted"],true,"{kind}: {deleted}");
        }
        Ok(())
    }).await
}

#[tokio::test]
async fn scope_narrowing_and_credential_replay_revoke_the_right_tokens() -> Result {
    live(|f| async move {
        let s = Server::start(&f, "", &[]).await?;
        let mut b = s.browser();
        b.login(EMAIL).await?;
        let id = s.register("Sync", CALLBACK).await?;
        let code = authorize_code(
            &s,
            &mut b,
            &id,
            CALLBACK,
            Some("mcp:read mcp:write mcp:delete offline_access"),
        )
        .await?;
        let full = s.exchange(&id, CALLBACK, &code).await?.json::<Value>().await?;
        let old_refresh = string(&full, "refresh_token")?;
        let narrowed = s
            .refresh(&id, old_refresh, Some("mcp:read offline_access"))
            .await?
            .json::<Value>()
            .await?;
        let access = string(&narrowed, "access_token")?;
        let refresh = string(&narrowed, "refresh_token")?;
        assert_ne!(refresh, old_refresh);
        assert_eq!(narrowed["scope"], "mcp:read offline_access");
        for (tool, scope) in [("create_book", "mcp:write"), ("delete_page", "mcp:delete")] {
            let denied = s.rpc(Some(access), "tools/call", json!({"name":tool})).await?;
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            let header = denied.headers()[header::WWW_AUTHENTICATE].to_str()?;
            assert!(
                header.contains(r#"error="insufficient_scope""#)
                    && header.contains(&format!("scope=\"{scope}\""))
            );
        }
        assert_eq!(
            s.refresh(&id, refresh, Some("mcp:read mcp:write"))
                .await?
                .json::<Value>()
                .await?["error"],
            "invalid_scope"
        );
        // Using a successor prevents a grace-window retry of the previous refresh token.
        assert_eq!(
            s.refresh(&id, old_refresh, None).await?.json::<Value>().await?["error"],
            "invalid_grant"
        );
        assert_eq!(
            s.rpc(Some(access), "ping", json!({})).await?.status(),
            StatusCode::UNAUTHORIZED
        );

        let code = authorize_code(&s, &mut b, &id, CALLBACK, None).await?;
        let issued = s.exchange(&id, CALLBACK, &code).await?.json::<Value>().await?;
        assert_eq!(issued["scope"], "mcp:read");
        assert!(issued.get("refresh_token").is_none());
        let access = string(&issued, "access_token")?;
        assert_eq!(
            s.rpc(Some(access), "ping", json!({})).await?.status(),
            StatusCode::OK
        );
        assert_eq!(
            s.exchange(&id, CALLBACK, &code).await?.json::<Value>().await?["error"],
            "invalid_grant"
        );
        assert_eq!(
            s.rpc(Some(access), "ping", json!({})).await?.status(),
            StatusCode::UNAUTHORIZED
        );

        let full = tokens(
            &s,
            &mut b,
            &id,
            CALLBACK,
            Some("mcp:read mcp:write offline_access"),
        )
        .await?;
        let old_refresh = string(&full, "refresh_token")?;
        let first = s
            .refresh(&id, old_refresh, Some("mcp:read offline_access"))
            .await?
            .json::<Value>()
            .await?;
        let retry = s.refresh(&id, old_refresh, None).await?.json::<Value>().await?;
        assert_eq!(retry["scope"], "mcp:read offline_access");
        assert_ne!(first["access_token"], retry["access_token"]);
        assert_eq!(
            s.rpc(Some(string(&first, "access_token")?), "ping", json!({}))
                .await?
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let full = tokens(&s, &mut b, &id, CALLBACK, Some("mcp:read offline_access")).await?;
        let old_refresh = string(&full, "refresh_token")?;
        let first = s
            .refresh(&id, old_refresh, Some("mcp:read"))
            .await?
            .json::<Value>()
            .await?;
        let retry = s.refresh(&id, old_refresh, None).await?.json::<Value>().await?;
        assert_eq!(retry["scope"], "mcp:read");
        assert!(first.get("refresh_token").is_none() && retry.get("refresh_token").is_none());
        assert_ne!(first["access_token"], retry["access_token"]);
        let write_only = tokens(&s, &mut b, &id, CALLBACK, Some("mcp:write")).await?;
        let denied = s
            .rpc(Some(string(&write_only, "access_token")?), "ping", json!({}))
            .await?;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert!(
            denied.headers()[header::WWW_AUTHENTICATE]
                .to_str()?
                .contains(r#"scope="mcp:read""#)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn consent_enforces_mfa_csrf_verdicts_switch_deny_and_per_account_limit() -> Result {
    use laravel_rust_google2fa_core::Google2Fa;
    use oxshelf_core::access::mfa::MfaValueRepo;

    live(|f| async move {
        let s = Server::start(
            &f,
            "/wiki",
            &[("MCP_OAUTH_APPROVALS_PER_HOUR", "3"), ("APP_NAME", "Test Wiki")],
        )
        .await?;
        let secret = "JBSWY3DPEHPK3PXP";
        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_KEY", KEY)])?;
        MfaValueRepo::new(&f.repo)
            .upsert_totp(cfg.app_key(), 1, secret, None)
            .await?;
        let client = s.register("Test Wіki", CALLBACK).await?;
        let pending = s.http.get(s.authorize(&client, CALLBACK, None)?).send().await?;
        let path = location(&pending)?;
        let mut b = s.browser();
        let guest = b.get(path).await?;
        assert_approval(&guest, "same-origin");
        let html = guest.text().await?;
        let guest_props = crate::inertia_test::parse_props(&html).ok_or("expected Inertia props")?;
        assert_eq!(guest_props["can_approve"].as_bool(), Some(false));
        assert_eq!(guest_props["mcpApp"]["verdict"], "Lookalike");
        let csrf_rejected = b.post(path, &[("decision", "approve")]).await?;
        assert_eq!(csrf_rejected.status().as_u16(), 419);
        assert_approval(&csrf_rejected, "same-origin");
        let sign_in = b
            .post(path, &[("_token", csrf(&html)?), ("decision", "sign_in")])
            .await?;
        assert_eq!(location(&sign_in)?, "/wiki/login");
        assert_eq!(location(&b.login(EMAIL).await?)?, "/wiki/mfa/verify");
        let mid_html = b.get(path).await?.text().await?;
        let mid_props = crate::inertia_test::parse_props(&mid_html).ok_or("expected Inertia props")?;
        assert_eq!(mid_props["can_approve"].as_bool(), Some(false));
        let verify = b.get(&s.url("/mfa/verify")).await?.text().await?;
        let now = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp())?;
        let code = Google2Fa::new().oath_totp(secret, now / 30)?;
        let signed_in = b
            .post(
                &s.url("/mfa/totp/verify"),
                &[("_token", csrf(&verify)?), ("code", &code)],
            )
            .await?;
        assert_eq!(location(&signed_in)?, path);

        let (claude_doc, claude_callback) = (
            "https://claude.ai/oauth/mcp-oauth-client-metadata",
            "https://claude.ai/api/mcp/auth_callback",
        );
        s.document(claude_doc, "Untrusted text", claude_callback);
        let verified = s
            .http
            .get(s.authorize(claude_doc, claude_callback, None)?)
            .send()
            .await?;
        let verified_html = b.get(location(&verified)?).await?.text().await?;
        let verified_props =
            crate::inertia_test::parse_props(&verified_html).ok_or("expected Inertia props")?;
        assert_eq!(verified_props["mcpApp"]["name"], "Claude");
        assert_eq!(verified_props["mcpApp"]["host"], "claude.ai");
        assert_eq!(verified_props["mcpApp"]["verdict"], "Verified");
        let local_doc = "https://claude.ai/oauth/claude-code-client-metadata";
        s.document(local_doc, "Untrusted text", "http://127.0.0.1/callback");
        let local = s
            .http
            .get(s.authorize(local_doc, "http://127.0.0.1/callback", None)?)
            .send()
            .await?;
        assert!(
            b.get(location(&local)?)
                .await?
                .text()
                .await?
                .contains("LocalProgram")
        );
        let other = s.register("Sample App", CALLBACK).await?;
        let unreviewed = s.http.get(s.authorize(&other, CALLBACK, None)?).send().await?;
        assert!(
            b.get(location(&unreviewed)?)
                .await?
                .text()
                .await?
                .contains("Unreviewed")
        );

        let html = b.get(path).await?.text().await?;
        let deny = b
            .post(path, &[("_token", csrf(&html)?), ("decision", "deny")])
            .await?;
        assert_approval(&deny, "no-referrer");
        assert_eq!(param(&Url::parse(location(&deny)?)?, "error")?, "access_denied");
        let expired = b.get(path).await?;
        assert_eq!(expired.status(), StatusCode::BAD_REQUEST);
        assert!(!expired.headers().contains_key(header::LOCATION));
        assert_approval(&expired, "same-origin");

        let pending = location(&verified)?;
        let html = b.get(pending).await?.text().await?;
        let approved = b.approve(pending).await?;
        assert!(param(&approved, "code")?.starts_with("oxshelf_ac_"));
        let pending = location(&local)?;
        let switched = b
            .post(pending, &[("_token", csrf(&html)?), ("decision", "switch")])
            .await?;
        assert_eq!(location(&switched)?, "/wiki/login");
        assert!(!b.get(pending).await?.text().await?.contains("value=\"approve\""));
        assert_eq!(location(&b.login(EMAIL).await?)?, "/wiki/mfa/verify");
        let verify = b.get(&s.url("/mfa/verify")).await?.text().await?;
        let code = Google2Fa::new().oath_totp(secret, now / 30 + 1)?;
        assert_eq!(
            location(
                &b.post(
                    &s.url("/mfa/totp/verify"),
                    &[("_token", csrf(&verify)?), ("code", &code)]
                )
                .await?
            )?,
            pending
        );
        let html = b.get(pending).await?.text().await?;
        let limited = b.post(pending, &approve_fields(&html)?).await?;
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_approval(&limited, "same-origin");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bearer_checks_live_account_state_and_joint_permissions() -> Result {
    use oxshelf_core::{
        entities::ContainerInput,
        models::{EntityKey, EntityType},
        permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
        revisions::PageInput,
        roles::RoleInput,
        users::UserInput,
    };

    live(|f| async move {
        let s = Server::start(&f,"/wiki",&[]).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let role = repo.create_role(&admin,&RoleInput {
            name:"MCP reader",description:"",external_auth_id:"",mfa_enforced:false,
            permissions:&[Permission::AccessMcp,Permission::AccessApi,Permission::BookViewAll,Permission::ChapterViewAll,Permission::PageViewAll,Permission::RevisionViewAll],
        }).await?;
        let email = "reader@example.invalid";
        let reader = repo.create_user(&admin,&UserInput {
            name:"Wiki Reader",email,password:Some(PASS),role_ids:&[role.id],
        }).await?;
        set_password(&f,reader.id,email).await?;
        let book = repo.create_book(&admin,&ContainerInput { name:"Private book", ..Default::default() }).await?.entity.key.id;
        let public = repo.create_book(&admin,&ContainerInput { name:"Readable book", ..Default::default() }).await?.entity.key.id;
        let chapter = repo.create_chapter(&admin,public,&ContainerInput { name:"Private chapter", ..Default::default() }).await?.entity.key.id;
        let input = |name| PageInput { name:Some(name),html:Some("<p>Content</p>"),..Default::default() };
        let page = repo.create_page(&admin,public,None,&input("Readable page")).await?.entity.key.id;
        let hidden = repo.create_page(&admin,public,None,&input("Private page")).await?.entity.key.id;
        let draft = repo.create_draft_page(&admin, public, None).await?.entity.key.id;
        let updater = PermissionsUpdater::new(repo);
        for (kind,id) in [(EntityType::Book,book),(EntityType::Chapter,chapter),(EntityType::Page,hidden)] {
            updater.update_entity_permissions(&admin,EntityKey::new(id,kind),&[EntityPermissionRule{
                role_id:role.id,..Default::default()
            }],None).await?;
        }

        let mut b = s.browser();
        assert_eq!(b.login(email).await?.status(),StatusCode::FOUND);
        let id = s.register("Reader",CALLBACK).await?;
        let access = tokens(&s,&mut b,&id,CALLBACK,Some("mcp:read mcp:write")).await?;
        let access = string(&access,"access_token")?;
        for (kind,id) in [("book",book),("chapter",chapter),("page",hidden),("page",draft)] {
            assert_eq!(s.tool(access,&format!("get_{kind}"),json!({"id":id})).await?["error"],"not_found");
        }
        let update = |id| json!({"id":id,"expected_revision_count":1,"html":"<p>New</p>"});
        let hidden_error = s.tool(access,"update_page",update(hidden)).await?;
        assert_eq!(hidden_error["error"],"not_found");
        assert_eq!(s.tool(access,"update_page",update(u64::from(u32::MAX))).await?,hidden_error);
        let visible = s.tool(access,"list_pages",json!({})).await?;
        assert_eq!(visible["total"],1);
        assert_eq!(visible["items"][0]["id"],page);
        let directly_shared = repo.create_page(&admin,book,None,&input("Direct grant")).await?.entity.key.id;
        let comment = oxshelf_core::collaboration::CommentRepo::new(repo)
            .api_create(&admin,directly_shared,"<p>Not navigable</p>",None,"").await?;
        updater.update_entity_permissions(&admin,EntityKey::new(directly_shared,EntityType::Page),
            &[EntityPermissionRule{role_id:role.id,view:true,..Default::default()}],None).await?;
        assert_eq!(s.tool(access,"get_page",json!({"id":directly_shared})).await?["id"],directly_shared);
        let absent = s.tool(access,"list_comments",json!({"page_id":u32::MAX})).await?;
        assert_eq!(absent["error"],"not_found");
        assert_eq!(s.tool(access,"list_comments",json!({"page_id":directly_shared})).await?,absent);
        let subpage = repo.create_sub_page(&admin,(public,None),hidden,&input("Private ancestry"),false).await?;
        oxshelf_core::collaboration::CommentRepo::new(repo)
            .api_create(&admin,subpage.entity.key.id,"<p>Private discussion</p>",None,"").await?;
        assert_eq!(s.tool(access,"list_comments",json!({"page_id":subpage.entity.key.id})).await?,absent);
        let rest = b.get(&s.url("/api/comments")).await?;
        assert_eq!(rest.status(),StatusCode::OK);
        let rest: Value = rest.json().await?;
        assert!(rest["data"].as_array().ok_or("missing comments")?.iter().all(|row| row["id"] != comment.id));
        let history = s.tool(access,"list_page_revisions",json!({"page_id":page})).await?;
        let revision = number(&history["items"][0],"id")?;
        let pivot = f.table("permission_role");
        let permissions = f.table("role_permissions");
        let remove = format!("DELETE pr FROM {pivot} pr JOIN {permissions} p ON pr.permission_id=p.id WHERE pr.role_id=? AND p.name=?");
        sqlx::query(AssertSqlSafe(remove.as_str())).bind(role.id).bind("revision-view-all").execute(&f.pool).await?;
        assert_eq!(s.tool(access,"get_page",json!({"id":page})).await?["id"],page);
        for name in ["list_page_revisions","get_page_revision","restore_page_revision"] {
            let input = match name {
                "list_page_revisions" => json!({"page_id":page}),
                "get_page_revision" => json!({"page_id":page,"revision_id":revision}),
                _ => json!({"page_id":page,"revision_id":revision,"expected_revision_count":1}),
            };
            assert_eq!(s.tool(access,name,input).await?["error"],"forbidden");
        }

        let roles = f.table("roles");
        let set_mfa = format!("UPDATE {roles} SET mfa_enforced=? WHERE id=?");
        sqlx::query(AssertSqlSafe(set_mfa.as_str())).bind(true).bind(role.id).execute(&f.pool).await?;
        assert_eq!(s.rpc(Some(access),"ping",json!({})).await?.status(),StatusCode::UNAUTHORIZED);
        sqlx::query(AssertSqlSafe(set_mfa.as_str())).bind(false).bind(role.id).execute(&f.pool).await?;
        assert_eq!(s.rpc(Some(access),"ping",json!({})).await?.status(),StatusCode::OK);

        let mut a = s.browser();
        a.login(EMAIL).await?;
        let edit = s.url(&format!("/settings/users/{}",reader.id));
        let html = a.get(&edit).await?.text().await?;
        let reset = a.post(&format!("{edit}/mfa"),&[("_token",csrf(&html)?),("_method","DELETE")]).await?;
        assert_eq!(reset.status(),StatusCode::FOUND);
        let grants = repo.mcp_oauth().connections(reader.id).await?;
        assert_eq!(grants.len(),1);
        assert!(grants[0].grant.revoked_at.is_some());
        assert_eq!(s.rpc(Some(access),"ping",json!({})).await?.status(),StatusCode::UNAUTHORIZED);
        b.login(email).await?;
        let issued = tokens(&s,&mut b,&id,CALLBACK,None).await?;
        let access = string(&issued,"access_token")?;
        sqlx::query(AssertSqlSafe(remove.as_str())).bind(role.id).bind("access-mcp").execute(&f.pool).await?;
        let denied = s.rpc(Some(access),"ping",json!({})).await?;
        assert_eq!(denied.status(),StatusCode::UNAUTHORIZED);
        assert!(denied.headers()[header::WWW_AUTHENTICATE].to_str()?.contains("invalid_token"));
        let pending = s.http.get(s.authorize(&id,CALLBACK,None)?).send().await?;
        let path = location(&pending)?;
        let html = b.get(path).await?.text().await?;
        let denied_props = crate::inertia_test::parse_props(&html).ok_or("expected Inertia Mcp/Approve props")?;
        assert_eq!(denied_props["can_approve"].as_bool(), Some(false));
        assert!(denied_props["account"].as_str().is_some());
        assert_eq!(b.post(path,&[("_token",csrf(&html)?),("decision","approve")]).await?.status(),StatusCode::FORBIDDEN);
        Ok(())
    }).await
}

#[tokio::test]
async fn machine_endpoints_fail_closed_on_untrusted_origin_and_invalid_oauth_input() -> Result {
    live(|f| async move {
        let s = Server::start(
            &f,
            "/wiki",
            &[("MCP_ALLOWED_ORIGINS", "https://client.example.test")],
        )
        .await?;
        for method in [Method::GET, Method::DELETE] {
            let reply = s.http.request(method, s.url("/mcp")).send().await?;
            assert_eq!(reply.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(reply.headers()[header::ALLOW], "POST, OPTIONS");
        }
        for origin in [s.origin.as_str(), "https://client.example.test"] {
            let reply = s
                .http
                .request(Method::OPTIONS, s.url("/mcp"))
                .header(header::ORIGIN, origin)
                .send()
                .await?;
            assert_eq!(reply.status(), StatusCode::NO_CONTENT);
            assert_eq!(reply.headers()[header::ALLOW], "GET, POST, DELETE, OPTIONS");
            assert_eq!(reply.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], origin);
        }
        for method in [Method::POST, Method::OPTIONS] {
            let reply = s
                .http
                .request(method, s.url("/mcp"))
                .header(header::ORIGIN, "https://other.invalid")
                .send()
                .await?;
            assert_eq!(reply.status(), StatusCode::FORBIDDEN);
            assert!(!reply.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        }
        for refused in [
            "https://127.0.0.1/client.json",
            "http://agent.example.test/client.json",
        ] {
            s.document(refused, "Refused app", CALLBACK);
            let failure = s.http.get(s.authorize(refused, CALLBACK, None)?).send().await?;
            assert_eq!(failure.status(), StatusCode::BAD_REQUEST);
            assert!(!failure.headers().contains_key(header::LOCATION));
        }
        let client = s.register("Example", CALLBACK).await?;
        let failure = s
            .http
            .get(s.authorize(&client, "https://unrelated.invalid/callback", None)?)
            .send()
            .await?;
        assert_eq!(failure.status(), StatusCode::BAD_REQUEST);
        assert!(!failure.headers().contains_key(header::LOCATION));
        let mut plain = s.authorize(&client, CALLBACK, None)?;
        let parts = plain
            .query_pairs()
            .filter(|(k, _)| k != "code_challenge_method")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>();
        plain
            .query_pairs_mut()
            .clear()
            .extend_pairs(parts)
            .append_pair("code_challenge_method", "plain");
        let reply = s.http.get(plain).send().await?;
        assert_eq!(
            param(&Url::parse(location(&reply)?)?, "error")?,
            "invalid_request"
        );
        assert_eq!(reply.headers()[header::REFERRER_POLICY], "no-referrer");
        let reply = s
            .http
            .get(s.authorize(&client, CALLBACK, Some("mcp:admin"))?)
            .send()
            .await?;
        let callback = Url::parse(location(&reply)?)?;
        assert_eq!(param(&callback, "error")?, "invalid_scope");
        assert_eq!(param(&callback, "iss")?, s.base);
        let mut b = s.browser();
        b.login(EMAIL).await?;
        let issued = tokens(&s, &mut b, &client, CALLBACK, None).await?;
        let access = string(&issued, "access_token")?;
        let malformed = s
            .http
            .post(s.url("/mcp"))
            .bearer_auth(access)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{")
            .send()
            .await?;
        assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
        assert_eq!(malformed.json::<Value>().await?["error"]["code"], -32700);
        let wrong = s
            .http
            .post(s.url("/mcp"))
            .bearer_auth(access)
            .body("no")
            .send()
            .await?;
        assert_eq!(wrong.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let too_large = s
            .http
            .post(s.url("/mcp"))
            .bearer_auth(access)
            .header(header::CONTENT_TYPE, "application/json")
            .body(vec![b' '; 2 * 1024 * 1024 + 1])
            .send()
            .await?;
        assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

        let disabled = Server::start(&f, "/wiki", &[("MCP_ENABLED", "false")]).await?;
        for (method, path) in [
            (Method::GET, "/.well-known/oauth-protected-resource/wiki/mcp"),
            (Method::GET, "/.well-known/oauth-authorization-server/wiki"),
            (Method::GET, "/wiki/oauth/authorize"),
            (Method::GET, "/wiki/oauth/approve/nonexistent"),
            (Method::POST, "/wiki/oauth/approve/nonexistent"),
            (Method::POST, "/wiki/oauth/register"),
            (Method::POST, "/wiki/oauth/token"),
            (Method::POST, "/wiki/oauth/revoke"),
            (Method::POST, "/wiki/mcp"),
            (Method::OPTIONS, "/wiki/mcp"),
        ] {
            let reply = disabled
                .http
                .request(method, format!("{}{path}", disabled.origin))
                .send()
                .await?;
            assert_eq!(reply.status(), StatusCode::NOT_FOUND, "{path}");
            assert!(!reply.headers().contains_key(header::SET_COOKIE));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cimd_cache_removes_callbacks_and_limits_before_fetching() -> Result {
    use laravel_rust_mcp_oauth::fetch::FetchError;

    live(|f| async move {
        let s = Server::start(
            &f,
            "/wiki",
            &[
                ("MCP_OAUTH_METADATA_CACHE_HOURS", "1"),
                ("MCP_OAUTH_METADATA_MAX_STALE_HOURS", "4"),
            ],
        )
        .await?;
        s.document(AGENT, "Example", CALLBACK);
        let store = f.repo.mcp_oauth();
        let pending = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let path = location(&pending)?;
        let table = f.table("mcp_oauth_clients");
        let age = format!(
            "UPDATE {table} SET metadata_fetched_at=UTC_TIMESTAMP(6)-INTERVAL 2 HOUR WHERE client_id=?"
        );
        sqlx::query(AssertSqlSafe(age.as_str()))
            .bind(AGENT)
            .execute(&f.pool)
            .await?;
        s.documents.insert(AGENT, Err(FetchError::Transient));
        assert_eq!(
            s.http
                .get(s.authorize(AGENT, CALLBACK, None)?)
                .send()
                .await?
                .status(),
            StatusCode::FOUND
        );

        let mut b = s.browser();
        b.login(EMAIL).await?;
        let html = b.get(path).await?.text().await?;
        s.document(AGENT, "Example", "https://replacement.example.test/callback");
        let removed = b.post(path, &approve_fields(&html)?).await?;
        assert_eq!(removed.status(), StatusCode::BAD_REQUEST);
        assert!(!removed.headers().contains_key(header::LOCATION));
        assert!(
            store
                .find_client(AGENT)
                .await?
                .is_some_and(|client| client.redirect_uris.is_empty())
        );

        let limited = Server::start(
            &f,
            "",
            &[
                ("MCP_OAUTH_AUTHORIZATIONS_PER_HOUR", "1"),
                ("MCP_OAUTH_DCR", "false"),
            ],
        )
        .await?;
        assert_eq!(
            limited
                .http
                .post(limited.url("/oauth/register"))
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            limited
                .http
                .get(limited.url("/oauth/authorize"))
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
        let untouched = "https://newagent.example.test/metadata.json";
        limited.document(untouched, "Never looked up", CALLBACK);
        assert_eq!(
            limited
                .http
                .get(limited.authorize(untouched, CALLBACK, None)?)
                .send()
                .await?
                .status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert!(store.find_client(untouched).await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn server_transport_rejects_http_unless_explicitly_exempt() -> Result {
    use oxshelf_core::{config::ConfigError, repository::Repository};

    for (env, enabled, allowed) in [
        (None, true, false),
        (Some(""), true, false),
        (Some("  "), true, false),
        (Some("staging"), true, false),
        (Some("production"), true, false),
        (Some("local"), true, true),
        (Some("testing"), true, true),
        (None, false, true),
    ] {
        let config = OxShelfConfig::from_pairs(
            [
                ("APP_URL", "http://localhost"),
                ("MCP_ENABLED", if enabled { "true" } else { "false" }),
                ("CACHE_DRIVER", "array"),
                ("MAIL_DRIVER", "array"),
            ]
            .into_iter()
            .chain(env.map(|value| ("APP_ENV", value))),
        );
        if allowed {
            let config = config?;
            assert_eq!(config.get("APP_ENV"), env.or(Some("production")));
            let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
            let pool = sqlx::mysql::MySqlPoolOptions::new().connect_lazy("mysql://localhost/wiki")?;
            let repo = Repository::new(pool, config.table_prefix().clone());
            let services = Services::load(&config, root).map_err(|error| error.to_string())?;
            WebApp::new(config, repo, services, root)?;
        } else {
            assert!(
                matches!(config, Err(ConfigError::Invalid("APP_URL (MCP requires HTTPS)"))),
                "{env:?}"
            );
            let dir = tempfile::tempdir()?;
            let mut serve = std::process::Command::new(env!("CARGO_BIN_EXE_oxshelf"));
            serve
                .arg("serve")
                .current_dir(dir.path())
                .env_clear()
                .env("APP_URL", "http://localhost")
                .env("MCP_ENABLED", "true")
                // Even if transport validation regresses, don't contact a live writer.
                .env("DB_PORT", "0");
            if let Some(value) = env {
                serve.env("APP_ENV", value);
            }
            let output = serve.output()?;
            assert!(!output.status.success());
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("MCP requires HTTPS"), "{env:?}: {stderr}");
        }
    }
    Ok(())
}

async fn age_cimd(f: &Fixture) -> Result {
    let clients = f.table("mcp_oauth_clients");
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE {clients} SET metadata_fetched_at=UTC_TIMESTAMP(6)-INTERVAL 2 HOUR WHERE client_id=?"
    )))
    .bind(AGENT)
    .execute(&f.pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn mfa_reset_invalidates_an_approval_paused_after_browser_authentication() -> Result {
    use laravel_rust_google2fa_core::Google2Fa;
    use oxshelf_core::access::mfa::{MfaSession, MfaValueRepo};

    live(|f| async move {
        let s = Server::start(&f, "/wiki", &[("MCP_OAUTH_METADATA_CACHE_HOURS", "1")]).await?;
        assert!(!MfaSession::new(&f.repo).user_role_enforces_mfa(1).await?);
        let secret = "JBSWY3DPEHPK3PXP";
        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_KEY", KEY)])?;
        MfaValueRepo::new(&f.repo)
            .upsert_totp(cfg.app_key(), 1, secret, None)
            .await?;

        let mut b = s.browser();
        assert_eq!(location(&b.login(EMAIL).await?)?, "/wiki/mfa/verify");
        let verify = b.get(&s.url("/mfa/verify")).await?.text().await?;
        let step = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp())? / 30;
        let totp = Google2Fa::new().oath_totp(secret, step)?;
        assert_eq!(
            b.post(
                &s.url("/mfa/totp/verify"),
                &[("_token", csrf(&verify)?), ("code", &totp)]
            )
            .await?
            .status(),
            StatusCode::FOUND
        );

        let mut stale = s.browser();
        assert_eq!(location(&stale.login(EMAIL).await?)?, "/wiki/mfa/verify");
        let verify = stale.get(&s.url("/mfa/verify")).await?.text().await?;
        let next_totp = Google2Fa::new().oath_totp(secret, step + 1)?;
        assert_eq!(
            stale
                .post(
                    &s.url("/mfa/totp/verify"),
                    &[("_token", csrf(&verify)?), ("code", &next_totp)]
                )
                .await?
                .status(),
            StatusCode::FOUND
        );
        assert!(stale.get(&s.url("/my-account/auth")).await?.status().is_success());

        s.document(AGENT, "Test agent", CALLBACK);
        let old_code = authorize_code(&s, &mut b, AGENT, CALLBACK, None).await?;
        let pending = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let path = location(&pending)?;
        let form = b.get(path).await?.text().await?;
        let fields = approve_fields(&form)?;

        age_cimd(&f).await?;
        let pause = Arc::new(FetchPause::default());
        *s.documents.pause.lock().await = Some(pause.clone());
        let reset_in_flight = async {
            tokio::time::timeout(Duration::from_secs(5), pause.started.notified()).await?;
            // Call the database path directly so no file-session sweep can hide
            // the stale session from a worker which has already authenticated it.
            let admin = f.repo.user_context(1).await?;
            let reset = f.repo.reset_user_mfa(&admin, 1).await;
            pause.resume.notify_one();
            reset?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        };
        let (reply, reset) = tokio::join!(b.post(path, &fields), reset_in_flight);
        reset?;
        assert_eq!(location(&reply?)?, "/wiki/login");
        assert_eq!(
            s.exchange(AGENT, CALLBACK, &old_code).await?.status(),
            StatusCode::BAD_REQUEST
        );
        let grants = f.repo.mcp_oauth().connections(1).await?;
        assert_eq!(grants.len(), 1);
        assert!(grants[0].grant.revoked_at.is_some());
        let codes = f.table("mcp_authorization_codes");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {codes}")))
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(count, 1);

        // This distinct session was not swept or rotated by the in-flight response.
        assert_eq!(
            location(&stale.get(&s.url("/my-account/auth")).await?)?,
            "/wiki/login"
        );
        assert_eq!(b.login(EMAIL).await?.status(), StatusCode::FOUND);
        let approved = b.approve(path).await?;
        assert_eq!(
            s.exchange(AGENT, CALLBACK, &param(&approved, "code")?)
                .await?
                .status(),
            StatusCode::OK
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cimd_consent_fetch_budget_is_shared_across_accounts_and_methods() -> Result {
    use oxshelf_core::{permissions::Permission, roles::RoleInput, users::UserInput};

    live(|f| async move {
        let s = Server::start(
            &f,
            "",
            &[
                ("MCP_OAUTH_AUTHORIZATIONS_PER_HOUR", "2"),
                ("MCP_OAUTH_METADATA_CACHE_HOURS", "1"),
            ],
        )
        .await?;
        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Consent testers",
                    description: "",
                    external_auth_id: "",
                    mfa_enforced: false,
                    permissions: &[Permission::AccessMcp],
                },
            )
            .await?;
        let email = "agent-reader@example.invalid";
        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let user = f
            .repo
            .clone()
            .with_auth_options(&cfg)
            .create_user(
                &admin,
                &UserInput {
                    name: "Agent reader",
                    email,
                    password: Some(PASS),
                    role_ids: &[role.id],
                },
            )
            .await?;
        set_password(&f, user.id, email).await?;

        s.document(AGENT, "Test agent", CALLBACK);
        let first = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let second = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let first = location(&first)?;
        let second = location(&second)?;
        assert_eq!(s.documents.fetches.load(Ordering::Relaxed), 1);
        let mut a = s.browser();
        let mut b = s.browser();
        a.login(EMAIL).await?;
        b.login(email).await?;
        let a_form = a.get(first).await?.text().await?;
        let b_form = b.get(second).await?.text().await?;
        age_cimd(&f).await?;
        let approved = a.post(first, &approve_fields(&a_form)?).await?;
        assert!(param(&Url::parse(location(&approved)?)?, "code")?.starts_with("oxshelf_ac_"));
        assert_eq!(s.documents.fetches.load(Ordering::Relaxed), 2);

        age_cimd(&f).await?;
        let denied = b.post(second, &approve_fields(&b_form)?).await?;
        assert_eq!(denied.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(!denied.headers().contains_key(header::LOCATION));
        assert_eq!(b.get(second).await?.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(s.documents.fetches.load(Ordering::Relaxed), 2);
        assert!(f.repo.mcp_oauth().connections(user.id).await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tag_activity_and_attribution_commit_together_and_database_failure_is_503() -> Result {
    live(|f| async move {
        let s = Server::start(&f, "", &[]).await?;
        let mut b = s.browser();
        b.login(EMAIL).await?;
        let client = s.register("Tag editor", CALLBACK).await?;
        let token = tokens(&s, &mut b, &client, CALLBACK, Some("mcp:read mcp:write")).await?;
        let access = string(&token, "access_token")?;
        let book = number(
            &s.tool(access, "create_book", json!({"name":"Tag test"})).await?,
            "id",
        )?;
        let page = number(
            &s.tool(
                access,
                "create_page",
                json!({"book_id":book,"name":"Tags","html":"<p>Original</p>"}),
            )
            .await?,
            "id",
        )?;
        let args = |value| json!({"entity_type":"page","id":page,"tags":[{"name":"Team","value":value}]});
        assert_eq!(
            s.tool(access, "update_entity_tags", args("Docs")).await?["tags"][0]["value"],
            "Docs"
        );

        let activities = f.table("activities");
        let attributions = f.table("mcp_activity_attributions");
        let updates = format!(
            "SELECT a.id,m.client_id FROM {activities} a LEFT JOIN {attributions} m ON a.id=m.activity_id
             WHERE a.type='page_update' AND a.loggable_type='page' AND a.loggable_id=?"
        );
        let fetch_updates = || {
            sqlx::query_as::<_, (u32, Option<String>)>(AssertSqlSafe(updates.as_str()))
                .bind(page)
                .fetch_all(&f.pool)
        };
        let committed = fetch_updates().await?;
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].1.as_deref(), Some(client.as_str()));

        // Block further attribution inserts after the committed baseline row using DDL supported
        // on both MariaDB 10.6 and MySQL 8.4 over the non-prepared SQL protocol.
        let baseline_activity_id = committed[0].0;
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER TABLE {attributions} ADD CHECK (activity_id <= {baseline_activity_id})"
        )))
        .execute(&f.pool)
        .await?;
        assert_eq!(
            s.rpc(Some(access), "ping", json!({})).await?.status(),
            StatusCode::OK
        );
        let response = s
            .rpc(
                Some(access),
                "tools/call",
                json!({"name":"update_entity_tags","arguments":args("Other")}),
            )
            .await?;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
        assert_eq!(
            response.json::<Value>().await?["error"],
            "temporarily_unavailable"
        );
        assert_eq!(fetch_updates().await?, committed);
        let tags = s.tool(access, "list_tags", json!({"name":"Team"})).await?;
        assert_eq!(tags["items"].as_array().ok_or("missing tags")?.len(), 1);
        assert_eq!(tags["items"][0]["value"], "Docs");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn verified_dcr_consent_identity_survives_registry_changes_and_labels_only_agent_revisions() -> Result {
    use oxshelf_core::{mcp::McpClientVerdict, revisions::PageInput};

    const KNOWN_CALLBACK: &str = "https://claude.com/api/mcp/auth_callback";
    live(|f| async move {
        let s = Server::start(&f, "", &[]).await?;
        let mut b = s.browser();
        b.login(EMAIL).await?;
        let client = s.register("Claude", KNOWN_CALLBACK).await?;
        let token = tokens(&s, &mut b, &client, KNOWN_CALLBACK, Some("mcp:read mcp:write")).await?;
        let access = string(&token, "access_token")?;
        let clients = f.table("mcp_oauth_clients");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {clients} SET name='OxShelf', redirect_uris=? WHERE client_id=?"
        )))
        .bind(json!([CALLBACK]))
        .bind(&client)
        .execute(&f.pool)
        .await?;
        let connected = b.get(&s.url("/my-account/auth")).await?.text().await?;
        assert!(connected.contains("by Claude on behalf of"));
        assert!(!connected.contains("look-alike") && !connected.contains("Local application"));

        let book = number(
            &s.tool(access, "create_book", json!({"name":"Shared book"}))
                .await?,
            "id",
        )?;
        let human = f.repo.user_context(1).await?;
        let first = f
            .repo
            .create_page(
                &human,
                book,
                None,
                &PageInput {
                    name: Some("Shared page"),
                    html: Some("<p>Human text</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let page = first.entity.key.id;
        s.tool(
            access,
            "update_page",
            json!({"id":page,"expected_revision_count":first.revision_count,"html":"<p>Agent text</p>"}),
        )
        .await?;
        let history = s
            .tool(access, "list_page_revisions", json!({"page_id":page}))
            .await?;
        let rows = history["items"].as_array().ok_or("missing revisions")?;
        assert_eq!(rows.len(), 2);
        let agent_rev = &rows[0];
        let human_rev = &rows[1];
        for row in rows {
            assert_eq!(row["created_by"], human.id());
            assert_eq!(row["author_name"], human.user().name);
        }
        assert!(human_rev["mcp_attribution"].is_null());
        let attribution = &agent_rev["mcp_attribution"];
        assert_eq!(attribution["client_name"], "Claude");
        assert_eq!(attribution["client_host"], "claude.com");
        assert_eq!(
            attribution["label"],
            format!("by Claude on behalf of {}", human.user().name)
        );
        let agent_id = number(agent_rev, "id")?;
        let stored = f
            .repo
            .revision_attribution(u32::try_from(agent_id)?)
            .await?
            .ok_or("missing attribution")?;
        assert_eq!(stored.client_verdict, McpClientVerdict::Verified);
        let detail = s
            .tool(
                access,
                "get_page_revision",
                json!({"page_id":page,"revision_id":agent_id}),
            )
            .await?;
        assert_eq!(detail["mcp_attribution"], *attribution);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn changed_cimd_identity_requires_a_fresh_confirmation() -> Result {
    use oxshelf_core::mcp::McpClientVerdict;

    live(|f| async move {
        let s = Server::start(&f, "", &[("MCP_OAUTH_METADATA_CACHE_HOURS", "1")]).await?;
        let mut b = s.browser();
        b.login(EMAIL).await?;
        s.document(AGENT, "Test agent", CALLBACK);
        let pending = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let path = location(&pending)?;
        let form = b.get(path).await?.text().await?;
        let form_props = crate::inertia_test::parse_props(&form).ok_or("expected Inertia props")?;
        assert_eq!(form_props["mcpApp"]["name"], "Test agent");
        assert_eq!(form_props["mcpApp"]["host"], "agent.example.test");
        assert_eq!(form_props["mcpApp"]["verdict"], "Unreviewed");
        let old_fields = approve_fields(&form)?;

        age_cimd(&f).await?;
        s.document(AGENT, "OxShelf", CALLBACK);
        let redisplayed = b.post(path, &old_fields).await?;
        assert_eq!(redisplayed.status(), StatusCode::OK);
        assert!(!redisplayed.headers().contains_key(header::LOCATION));
        let updated = redisplayed.text().await?;
        let updated_props = crate::inertia_test::parse_props(&updated).ok_or("expected Inertia props")?;
        assert_eq!(updated_props["mcpApp"]["name"], "OxShelf");
        assert_eq!(updated_props["mcpApp"]["host"], "agent.example.test");
        assert_eq!(updated_props["mcpApp"]["verdict"], "Lookalike");
        assert_eq!(updated_props["changed"].as_bool(), Some(true));
        assert_eq!(updated_props["mcpApp"]["imitates"], "OxShelf");
        assert!(f.repo.mcp_oauth().connections(1).await?.is_empty());
        let codes = f.table("mcp_authorization_codes");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {codes}")))
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(count, 0);

        // A form from the original tab cannot use the snapshot saved by redisplay.
        assert_eq!(b.post(path, &old_fields).await?.status(), StatusCode::OK);
        let approved = b.post(path, &approve_fields(&updated)?).await?;
        let callback = Url::parse(location(&approved)?)?;
        assert!(param(&callback, "code")?.starts_with("oxshelf_ac_"));
        let grants = f.repo.mcp_oauth().connections(1).await?;
        assert_eq!(grants.len(), 1);
        let identity = grants[0].identity.as_ref().ok_or("missing approved identity")?;
        assert_eq!(identity.client_name, "OxShelf");
        assert_eq!(identity.client_host, "agent.example.test");
        assert_eq!(identity.client_verdict, McpClientVerdict::Lookalike);
        let next = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let next = location(&next)?;
        // A CSRF-valid approval sent without a prior GET also needs redisplay.
        let unsighted = b
            .post(next, &[("_token", csrf(&updated)?), ("decision", "approve")])
            .await?;
        assert_eq!(unsighted.status(), StatusCode::OK);
        assert!(unsighted.text().await?.contains("Lookalike"));

        // Metadata can change again, but the user can always decline.
        age_cimd(&f).await?;
        s.document(AGENT, "Different agent", CALLBACK);
        let denied = b
            .post(next, &[("_token", csrf(&updated)?), ("decision", "deny")])
            .await?;
        assert_eq!(param(&Url::parse(location(&denied)?)?, "error")?, "access_denied");
        assert_eq!(b.get(next).await?.status(), StatusCode::BAD_REQUEST);
        assert_eq!(f.repo.mcp_oauth().connections(1).await?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wiki_rename_between_get_and_post_requires_fresh_consent() -> Result {
    wiki_rename_requires_fresh_consent(false).await
}

#[tokio::test]
async fn wiki_rename_during_metadata_refresh_requires_fresh_consent() -> Result {
    wiki_rename_requires_fresh_consent(true).await
}

async fn wiki_rename_requires_fresh_consent(in_flight: bool) -> Result {
    use oxshelf_core::{mcp::McpClientVerdict, settings::SettingsRepo};

    live(move |f| async move {
        const NAME: &str = "Example Knowledge Hub";
        let s = Server::start(&f, "", &[("MCP_OAUTH_METADATA_CACHE_HOURS", "1")]).await?;
        let mut browser = s.browser();
        browser.login(EMAIL).await?;
        s.document(AGENT, NAME, CALLBACK);
        let pending = s.http.get(s.authorize(AGENT, CALLBACK, None)?).send().await?;
        let path = location(&pending)?;
        let pending_id = path.rsplit('/').next().ok_or("missing request id")?;
        let form = browser.get(path).await?.text().await?;
        let form_props = crate::inertia_test::parse_props(&form).ok_or("expected Inertia props")?;
        assert_eq!(form_props["mcpApp"]["name"], NAME);
        assert_eq!(form_props["mcpApp"]["host"], "agent.example.test");
        assert_eq!(form_props["mcpApp"]["verdict"], "Unreviewed");
        let fields = approve_fields(&form)?;
        let settings = SettingsRepo::new(&f.repo);
        let reply = if in_flight {
            age_cimd(&f).await?;
            let admin = f.repo.user_context(1).await?;
            let pause = Arc::new(FetchPause::default());
            *s.documents.pause.lock().await = Some(pause.clone());
            let rename = async {
                tokio::time::timeout(Duration::from_secs(5), pause.started.notified()).await?;
                let renamed = settings
                    .update_application_settings(&admin, "general", &[("app-name", json!(NAME))])
                    .await;
                pause.resume.notify_one();
                renamed?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            };
            let (reply, renamed) = tokio::join!(browser.post(path, &fields), rename);
            renamed?;
            reply?
        } else {
            settings.set("app-name", &json!(NAME)).await?;
            browser.post(path, &fields).await?
        };

        assert_eq!(reply.status(), StatusCode::OK);
        assert!(!reply.headers().contains_key(header::LOCATION));
        let updated = reply.text().await?;
        let updated_props = crate::inertia_test::parse_props(&updated).ok_or("expected Inertia props")?;
        assert_eq!(updated_props["mcpApp"]["name"], NAME);
        assert_eq!(updated_props["mcpApp"]["host"], "agent.example.test");
        assert_eq!(updated_props["mcpApp"]["verdict"], "Lookalike");
        assert_eq!(updated_props["changed"].as_bool(), Some(true));
        assert_eq!(updated_props["mcpApp"]["imitates"], NAME);
        let store = f.repo.mcp_oauth();
        assert!(
            store
                .find_live_pending(pending_id, time::OffsetDateTime::now_utc())
                .await?
                .is_some()
        );
        assert!(store.connections(1).await?.is_empty());
        let codes = f.table("mcp_authorization_codes");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {codes}")))
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(count, 0);

        let approved = browser.post(path, &approve_fields(&updated)?).await?;
        assert!(param(&Url::parse(location(&approved)?)?, "code")?.starts_with("oxshelf_ac_"));
        assert!(
            store
                .find_live_pending(pending_id, time::OffsetDateTime::now_utc())
                .await?
                .is_none()
        );
        let connections = store.connections(1).await?;
        assert_eq!(connections.len(), 1);
        let identity = connections[0]
            .identity
            .as_ref()
            .ok_or("missing approved identity")?;
        assert_eq!(identity.client_name, NAME);
        assert_eq!(identity.client_host, "agent.example.test");
        assert_eq!(identity.client_verdict, McpClientVerdict::Lookalike);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn legacy_callback_evidence_matches_between_connections_and_revision_attribution() -> Result {
    use oxshelf_core::mcp::McpClientVerdict;

    const KNOWN_CALLBACK: &str = "https://claude.com/api/mcp/auth_callback";
    live(|f| async move {
        let s = Server::start(&f, "", &[]).await?;
        let mut b = s.browser();
        b.login(EMAIL).await?;
        let client = s.register("Claude", KNOWN_CALLBACK).await?;
        let token = tokens(&s, &mut b, &client, KNOWN_CALLBACK, Some("mcp:read mcp:write")).await?;
        let access = string(&token, "access_token")?;
        let store = f.repo.mcp_oauth();
        let grant = store.connections(1).await?.pop().ok_or("missing grant")?.grant;
        let identities = f.table("mcp_grant_identities");
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {identities} WHERE grant_id=?")))
            .bind(&grant.id).execute(&f.pool).await?;

        let book = number(&s.tool(access, "create_book", json!({"name":"Legacy book"})).await?, "id")?;
        let human = f.repo.user_context(1).await?;
        for callback in [Some(KNOWN_CALLBACK), None] {
            if callback.is_none() {
                let codes = f.table("mcp_authorization_codes");
                // Even a case-only path change is a distinct, ambiguous callback.
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {codes} (mcp_grant_id, code_hash, redirect_uri, code_challenge, scopes, expires_at)
                     SELECT mcp_grant_id, SHA2('legacy-second-code', 256), ?, code_challenge, scopes, expires_at
                     FROM {codes} WHERE mcp_grant_id=?"
                )))
                .bind("https://claude.com/api/mcp/AUTH_callback")
                .bind(&grant.id).execute(&f.pool).await?;
            }
            let connection = store.connections(1).await?.pop().ok_or("missing legacy connection")?;
            assert!(connection.identity.is_none());
            assert_eq!(connection.redirect_uri.as_deref(), callback);

            let created = s.tool(access, "create_page", json!({
                "book_id":book,"name":format!("Legacy page {}", callback.is_some()),"html":"<p>Agent text</p>"
            })).await?;
            let history = s.tool(access,"list_page_revisions",json!({"page_id":number(&created, "id")?})).await?;
            let rev_id = number(&history["items"][0], "id")?;
            let attribution = f.repo.revision_attribution(u32::try_from(rev_id)?).await?
                .ok_or("missing legacy revision attribution")?;
            assert_eq!(attribution.client_name, "Claude");
            if callback.is_some() {
                assert_eq!(attribution.client_verdict, McpClientVerdict::Verified);
                assert_eq!(attribution.client_host, "claude.com");
            } else {
                assert_ne!(attribution.client_verdict, McpClientVerdict::Verified);
                assert_eq!(attribution.client_host, "Local application");
            }
            let label = attribution.format_actor_label(&human.user().name);
            let page = b.get(&s.url("/my-account/auth")).await?.text().await?;
            // HTML-escape the single quotes in a possible unreviewed claim.
            let escaped = label.replace('\'', "&#039;");
            assert!(page.contains(&label) || page.contains(&escaped), "missing connection label {label}");
        }
        Ok(())
    }).await
}

#[tokio::test]
async fn account_auth_exposes_mcp_setup_endpoint_and_access_state() -> Result {
    use oxshelf_core::{permissions::Permission, roles::RoleInput, users::UserInput};

    live(|f| async move {
        let s_root = Server::start(&f, "", &[]).await?;
        let mut b_root = s_root.browser();
        assert_eq!(b_root.login(EMAIL).await?.status(), StatusCode::FOUND);
        let root_resp = b_root.get(&s_root.url("/my-account/auth")).await?;
        assert_eq!(root_resp.status(), StatusCode::OK);
        let root_html = root_resp.text().await?;
        let root_props =
            crate::inertia_test::parse_props(&root_html).ok_or("missing root Account/Auth props")?;
        assert_eq!(root_props["app"]["mcpEnabled"], true);
        assert_eq!(root_props["mcp_endpoint"], s_root.url("/mcp"));
        assert_eq!(
            root_props["mcp_discovery_url"],
            format!("{}/.well-known/oauth-protected-resource/mcp", s_root.origin)
        );

        let s = Server::start(&f, "/kb", &[]).await?;
        let mut b = s.browser();
        assert_eq!(b.login(EMAIL).await?.status(), StatusCode::FOUND);
        let admin_resp = b.get(&s.url("/my-account/auth")).await?;
        assert_eq!(admin_resp.status(), StatusCode::OK);
        let admin_html = admin_resp.text().await?;
        let admin_props =
            crate::inertia_test::parse_props(&admin_html).ok_or("missing Account/Auth props")?;
        assert_eq!(admin_props["app"]["mcpEnabled"], true);
        assert_eq!(admin_props["mcp_enabled"], true);
        assert_eq!(admin_props["mcp_can_access"], true);
        assert_eq!(admin_props["mcp_dcr_enabled"], true);
        assert_eq!(admin_props["mcp_cimd_enabled"], true);
        assert_eq!(admin_props["mcp_endpoint"], s.url("/mcp"));
        assert_eq!(
            admin_props["mcp_discovery_url"],
            format!("{}/.well-known/oauth-protected-resource/kb/mcp", s.origin)
        );

        let admin = f.repo.user_context(1).await?;
        let limited_role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "No MCP Reader",
                    description: "",
                    external_auth_id: "",
                    mfa_enforced: false,
                    permissions: &[Permission::BookViewAll],
                },
            )
            .await?;
        let limited_email = "no-mcp@example.invalid";
        let limited_user = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Limited User",
                    email: limited_email,
                    password: Some(PASS),
                    role_ids: &[limited_role.id],
                },
            )
            .await?;
        set_password(&f, limited_user.id, limited_email).await?;
        let mut b2 = s.browser();
        assert_eq!(b2.login(limited_email).await?.status(), StatusCode::FOUND);
        let limited_resp = b2.get(&s.url("/my-account/auth")).await?;
        assert_eq!(limited_resp.status(), StatusCode::OK);
        let limited_html = limited_resp.text().await?;
        let limited_props =
            crate::inertia_test::parse_props(&limited_html).ok_or("missing limited Auth props")?;
        assert_eq!(limited_props["app"]["mcpEnabled"], true);
        assert_eq!(limited_props["mcp_enabled"], true);
        assert_eq!(limited_props["mcp_can_access"], false);
        assert_eq!(limited_props["mcp_endpoint"], s.url("/mcp"));

        let s_disabled = Server::start(
            &f,
            "/kb",
            &[
                ("MCP_ENABLED", "false"),
                ("MCP_OAUTH_DCR", "false"),
                ("MCP_OAUTH_CIMD", "false"),
            ],
        )
        .await?;
        let mut b3 = s_disabled.browser();
        assert_eq!(b3.login(EMAIL).await?.status(), StatusCode::FOUND);
        let disabled_resp = b3.get(&s_disabled.url("/my-account/auth")).await?;
        assert_eq!(disabled_resp.status(), StatusCode::OK);
        let disabled_html = disabled_resp.text().await?;
        let disabled_props =
            crate::inertia_test::parse_props(&disabled_html).ok_or("missing disabled Auth props")?;
        assert_eq!(disabled_props["app"]["mcpEnabled"], false);
        assert_eq!(disabled_props["mcp_enabled"], false);
        assert_eq!(disabled_props["mcp_dcr_enabled"], false);
        assert_eq!(disabled_props["mcp_cimd_enabled"], false);
        assert_eq!(disabled_props["mcp_connections"], json!([]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn markdown_mirror_mcp_sqlite() -> Result {
    let dir = tempfile::tempdir()?;
    let pool = DbPool::connect(
        DbKind::Sqlite,
        &format!("sqlite://{}/mcp.sqlite?mode=rwc", dir.path().display()),
        4,
    )
    .await?;
    let prefix = TablePrefix::default();
    schema::migrate_db(&pool, &prefix).await?;
    let users = prefix.quoted_table(DbKind::Sqlite, "users");
    let password = bcrypt::hash(PASS, 4)?;
    pool.acquire()
        .await?
        .execute(
            Sql::new(AssertSqlSafe(format!(
                "UPDATE {users} SET email=?,password=?,email_confirmed=1 WHERE id=1"
            )))
            .bind(EMAIL)
            .bind(password.as_str()),
        )
        .await?;
    let repo = Repository::new(pool.clone(), prefix.clone());
    let server = Server::start_with_repository(repo.clone(), "/wiki", &[]).await?;
    check_markdown_mirror_mcp(
        &server,
        &repo,
        &pool,
        &prefix.quoted_table(DbKind::Sqlite, "entity_page_data"),
    )
    .await
}

#[tokio::test]
async fn markdown_mirror_mcp_mysql_family() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "/wiki", &[]).await?;
        let pool = DbPool::from(f.pool.clone());
        check_markdown_mirror_mcp(&server, &f.repo, &pool, &f.table("entity_page_data")).await
    })
    .await
}

async fn check_markdown_mirror_mcp(s: &Server, repo: &Repository, pool: &DbPool, page_data: &str) -> Result {
    let mut b = s.browser();
    assert_eq!(b.login(EMAIL).await?.status(), StatusCode::FOUND);
    let client = s.register("Notes reader", CALLBACK).await?;
    let full = tokens(s, &mut b, &client, CALLBACK, Some("mcp:read mcp:write")).await?;
    let access = string(&full, "access_token")?;
    let book = s
        .tool(access, "create_book", json!({"name":"Field guide"}))
        .await?;
    let book_id = number(&book, "id")?;
    let slug = repo.book(book_id).await?.ok_or("book missing")?.entity.slug;
    let folder = tempfile::tempdir()?;
    std::fs::write(folder.path().join("guide.md"), "# Guide\n\nRead this page.")?;
    let actor = repo.user_context(1).await?;
    oxshelf_core::mirror::apply::run(repo, &actor, &slug, folder.path(), &Default::default()).await?;

    let pages = s.tool(access, "list_pages", json!({"book_id":book_id})).await?;
    let page = number(&pages["items"][0], "id")?;
    let response = s
        .rpc(
            Some(access),
            "tools/call",
            json!({
                "name": "update_page",
                "arguments": {"id":page,"expected_revision_count":1,"html":"<p>New text.</p>"},
            }),
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let rpc: Value = response.json().await?;
    assert_eq!(rpc["result"]["isError"], true);
    let rejected = &rpc["result"]["structuredContent"];
    assert_eq!(rejected["error"], "mirrored_read_only");
    assert!(string(rejected, "message")?.contains("guide.md"));
    let read = s.tool(access, "get_page", json!({"id":page})).await?;
    assert_eq!(read["markdown"], "");
    assert!(string(&read, "html")?.contains("Read this page."));
    let comment = s
        .tool(
            access,
            "create_comment",
            json!({"page_id":page,"html":"<p>A note</p>"}),
        )
        .await?;
    assert!(number(&comment, "id")? > 0);

    // A legacy import can already have an individual over-limit block.
    let html = format!("<p>{}</p>", "x".repeat(1024 * 1024 + 8));
    pool.acquire()
        .await?
        .execute(
            Sql::new(AssertSqlSafe(format!(
                "UPDATE {page_data} SET html=? WHERE page_id=?"
            )))
            .bind(html.as_str())
            .bind(i64::try_from(page)?),
        )
        .await?;
    let read = s.tool(access, "get_page", json!({"id":page})).await?;
    assert!(string(&read, "html")?.starts_with("&lt;p&gt;"));
    Ok(())
}
