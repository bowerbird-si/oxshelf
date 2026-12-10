//! Exercises queued activity delivery from the mounted REST and web routers.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{ConnectInfo, State},
    http::{Method, Request, Response, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    config::OxShelfConfig,
    entities::ContainerInput,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
    webhooks::WebhookRepo,
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailConfig, MailTransport, SendFuture};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[derive(Clone, Default)]
struct Mail(Arc<ArrayTransport>);
impl MailTransport for Mail {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        self.0.send(message)
    }
}

struct Harness {
    app: Arc<WebApp>,
    router: Router,
    auth: String,
    cookie: String,
    mail: Mail,
    tmp: tempfile::TempDir,
}

impl Harness {
    async fn new(f: &Fixture, hosts: &str) -> Result<Self> {
        Self::with_transport(f, hosts, None).await
    }

    async fn with_transport(
        f: &Fixture,
        hosts: &str,
        transport: Option<Box<dyn MailTransport>>,
    ) -> Result<Self> {
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://example.test/wiki"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
            ("ALLOWED_SSR_HOSTS", hosts),
            ("IP_ADDRESS_PRECISION", "2"),
        ])?;
        let root = Path::new(ROOT);
        let tmp = tempfile::tempdir()?;
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let store = FileSessions::new(tmp.path(), Duration::from_secs(3600));
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&f.pool)
            .await?;
        let admin = f.repo.session_user(1).await?.ok_or("missing session user")?;
        store.write(SESSION,&serde_json::to_vec(&json!({
            "csrf":CSRF,"user_id":1,"fingerprint":admin.session_fingerprint(CSRF.as_bytes()),"flash":{},"old":{},"errors":{}
        }))?)?;
        services.sessions = Box::new(store);
        let mail = Mail::default();
        services.mail = transport.unwrap_or_else(|| Box::new(mail.clone()));
        let repo = f.repo.clone().with_auth_options(&config);
        let token = ApiTokenRepo::new(&repo)
            .create(&admin, 1, "M3c test", None)
            .await?;
        let cookie = format!("{}={SESSION}", config.session_cookie_name());
        let app = Arc::new(WebApp::new(config, repo, services, root)?);
        let router = app.manual_queue_router();
        Ok(Self {
            app,
            router,
            auth: format!("Token {}:{}", token.token.token_id, token.secret),
            cookie,
            mail,
            tmp,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: String,
    ) -> Result<Response<Body>> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/wiki{path}"))
            .extension(ConnectInfo("203.0.113.42:30000".parse::<SocketAddr>()?));
        for (key, value) in headers {
            request = request.header(*key, *value);
        }
        Ok(self
            .router
            .clone()
            .oneshot(request.body(Body::from(body))?)
            .await?)
    }

    async fn web(&self, method: Method, path: &str, form: &[(&str, &str)]) -> Result<Response<Body>> {
        let body = {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.extend_pairs(form.iter().copied());
            query.finish()
        };
        self.send(
            method,
            path,
            &[
                ("cookie", &self.cookie),
                ("x-csrf-token", CSRF),
                ("content-type", "application/x-www-form-urlencoded"),
            ],
            body,
        )
        .await
    }

    async fn sign_in_as(&self, f: &Fixture, id: u32) -> Result {
        let user = f.repo.session_user(id).await?.ok_or("missing session user")?;
        FileSessions::new(self.tmp.path(), Duration::from_secs(3600)).write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf":CSRF,"user_id":id,"fingerprint":user.session_fingerprint(CSRF.as_bytes()),
                "flash":{},"old":{},"errors":{}
            }))?,
        )?;
        Ok(())
    }

    async fn hook(&self, name: &str, endpoint: &str, events: &[&str], active: bool) -> Result {
        let mut form = vec![
            ("name", name),
            ("endpoint", endpoint),
            ("timeout", "4"),
            ("active", if active { "true" } else { "false" }),
        ];
        form.extend(events.iter().map(|&event| ("events[]", event)));
        assert_eq!(
            self.web(Method::POST, "/settings/webhooks/create", &form)
                .await?
                .status(),
            StatusCode::FOUND
        );
        Ok(())
    }

    async fn html(&self, path: &str) -> Result<String> {
        contents(self.web(Method::GET, path, &[]).await?, StatusCode::OK).await
    }

    async fn api(&self, method: Method, path: &str, body: Value) -> Result<Value> {
        let response = self
            .send(
                method,
                path,
                &[
                    ("authorization", &self.auth),
                    ("content-type", "application/json"),
                ],
                if body.is_null() {
                    String::new()
                } else {
                    body.to_string()
                },
            )
            .await?;
        Ok(serde_json::from_str(&contents(response, StatusCode::OK).await?)?)
    }
}

async fn contents(response: Response<Body>, status: StatusCode) -> Result<String> {
    let code = response.status();
    let body = String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await?.to_vec())?;
    assert_eq!(code, status, "{}", body.chars().take(500).collect::<String>());
    Ok(body)
}

#[derive(Clone)]
struct Captures(Arc<Mutex<Vec<Value>>>);

async fn collect(State(captures): State<Captures>, body: Bytes) -> impl IntoResponse {
    if let (Ok(value), Ok(mut captures)) = (serde_json::from_slice(&body), captures.0.lock()) {
        captures.push(value);
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    }
}

async fn grant_notifications(f: &Fixture) -> Result {
    let table = f.table("permission_role");
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {table} (permission_id,role_id) VALUES (78,2)"
    )))
    .execute(&f.pool)
    .await?;
    Ok(())
}

async fn editor(f: &Fixture, name: &str, email: &str) -> Result<u32> {
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
    let repo = f.repo.clone().with_auth_options(&config);
    let admin = repo.user_context(1).await?;
    Ok(repo
        .create_user(
            &admin,
            &UserInput {
                name,
                email,
                password: Some("fixture-only password"),
                role_ids: &[2],
            },
        )
        .await?
        .id)
}

async fn watch(f: &Fixture, user: u32, key: EntityKey, level: u8) -> Result {
    let table = f.table("watches");
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {table} (user_id,watchable_id,watchable_type,level) VALUES (?,?,?,?)"
    )))
    .bind(user)
    .bind(key.id)
    .bind(key.kind.as_str())
    .bind(level)
    .execute(&f.pool)
    .await?;
    Ok(())
}

fn assert_no_bodies(value: &Value) -> Result {
    let fields = value.as_object().ok_or("expected webhook object")?;
    for field in ["html", "text", "markdown"] {
        assert!(!fields.contains_key(field), "unexpected {field}");
    }
    Ok(())
}

fn assert_public_user(value: &Value) -> Result {
    let fields = value.as_object().ok_or("expected public user")?;
    let keys: std::collections::BTreeSet<_> = fields.keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "name", "slug"].into_iter().collect());
    Ok(())
}

#[tokio::test]
async fn api_activity_audit_hook_and_notification_share_the_committed_event() -> Result {
    live(|f| async move {
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = sock.local_addr()?;
        let origin = format!("http://localhost:{}",addr.port());
        let captures = Captures(Default::default());
        let blocked = format!("http://{addr}/capture");
        let routes = Router::new().route("/capture",post(collect))
            .route("/error",post(||async{StatusCode::INTERNAL_SERVER_ERROR}))
            .route("/redirect",post(move ||async move{(StatusCode::FOUND,[(header::LOCATION,blocked)])}))
            .route("/same",post(||async{(StatusCode::PERMANENT_REDIRECT,[(header::LOCATION,"/capture")])}))
            .with_state(captures.clone());
        let server = tokio::spawn(async move { axum::serve(sock,routes).await });
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS","4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin,&ContainerInput {name:"Hidden Parent",..Default::default()}).await?;
        let book_id = book.entity.key.id;
        grant_notifications(&f).await?;
        let unreadable = repo.create_role(&admin, &RoleInput {
            name: "Notifications without page access", permissions: &[Permission::ReceiveNotifications],
            ..Default::default()
        }).await?.id;
        let mut recipients = Vec::new();
        for name in ["Watcher","Mentioned","Ignored","No Grant","Unreadable"] {
            recipients.push(repo.create_user(&admin,&UserInput {
                name, email:&format!("{}@example.test",name.replace(' ',"").to_lowercase()),
                password:Some("fixture-only password"),role_ids:&[match name { "No Grant" => 3, "Unreadable" => unreadable, _ => 2 }],
            }).await?.id);
        }
        let watches = f.table("watches");
        for user in [1,recipients[0],recipients[2],recipients[3],recipients[4]] {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {watches} (user_id,watchable_id,watchable_type,level) VALUES (?,?,'book',3)")))
                .bind(user).bind(book_id).execute(&f.pool).await?;
        }
        let h = Harness::new(&f,&format!("{origin} *")).await?;
        for (name, endpoint, event) in [
            ("Only pages",format!("{origin}/same"),"page_create"),
            ("Fail",format!("{origin}/error"),"page_update"),
            ("Comments",format!("{origin}/capture"),"comment_create"),
            ("Blocked redirect",format!("{origin}/redirect"),"comment_create"),
        ] {
            let response = h.web(Method::POST,"/settings/webhooks/create",&[
                ("name",name),("endpoint",&endpoint),("active","true"),("timeout","4"),("events[]",event)
            ]).await?;
            assert_eq!(response.status(),StatusCode::FOUND);
        }
        let page = h.api(Method::POST,"/api/pages",json!({"book_id":book_id,"name":"Delivery Test","html":"<p>First</p>"})).await?;
        let page_id = page["id"].as_u64().ok_or("page ID")?;
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {watches} (user_id,watchable_id,watchable_type,level) VALUES (?,?,'page',0)")))
            .bind(recipients[2]).bind(page_id).execute(&f.pool).await?;
        let permissions = PermissionsUpdater::new(&repo);
        permissions.update_entity_permissions(&admin, EntityKey::new(page_id, EntityType::Page), &[EntityPermissionRule {
            role_id: 2, view:true, ..Default::default()
        }], None).await?;
        h.api(Method::PUT,&format!("/api/pages/{page_id}"),json!({"html":"<p>Second</p>"})).await?;
        let comment = format!("<p>Hello <a data-mention-user-id=\"{}\">@Mentioned</a> <a data-mention-user-id=\"{}\">@Ignored</a></p>",recipients[1],recipients[2]);
        let created = h.api(Method::POST,"/api/comments",json!({"page_id":page_id,"html":comment})).await?;
        let comment_id = created["id"].as_u64().ok_or("comment ID")?;
        h.api(Method::PUT,&format!("/api/comments/{comment_id}"),json!({"html":format!("{comment}<p>Edited</p>")})).await?;
        let audit = h.api(Method::GET,"/api/audit-log?filter[type]=page_create",Value::Null).await?;
        assert_eq!(audit["total"],1);
        assert_eq!(audit["data"][0]["ip"],"203.0.x.x");
        let page = h.html("/settings/audit?event=page_create&user=1&ip=203.0.&sort=type").await?;
        assert!(page.contains("Delivery Test") && page.contains("203.0.x.x"));
        for path in [
            "/settings/audit?event=page_create&ip=%25",
            "/settings/audit?event=page_create&user=invalid",
            "/settings/audit?event=page_create&user=0",
        ] {
            assert!(!h.html(path).await?.contains("Delivery Test"));
        }
        let activities = f.table("activities");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {activities} SET created_at='2025-11-02 12:00:00' WHERE type='page_create'"
        ))).execute(&f.pool).await?;
        assert!(!h.html("/settings/audit?event=page_create&date_to=2025-11-02").await?.contains("Delivery Test"));
        assert!(h.html("/settings/audit?event=page_create&date_to=2025-11-02%2012:00:00").await?.contains("Delivery Test"));
        assert_eq!(h.web(Method::POST,"/settings/maintenance/regenerate-references",&[]).await?.status(),StatusCode::FOUND);
        for event in ["comment_create","maintenance_action_run"] {
            let item = h.api(Method::GET,&format!("/api/audit-log?filter[type]={event}"),Value::Null).await?;
            assert_eq!(item["total"],1);
            let row = item["data"][0].as_object().ok_or("audit object")?;
            assert_eq!(row.get("loggable_id"),Some(&Value::Null));
            assert_eq!(row.get("loggable_type"),Some(&Value::Null));
        }
        assert!(h.app.drain_jobs().await? >= 3);
        {
            let payloads = captures.0.lock().map_err(|_|"capture lock")?;
            assert_eq!(payloads.len(),2);
            let payload = payloads.iter().find(|p| p["event"] == "page_create").ok_or("page event")?;
            let comment_payload = payloads.iter().find(|p| p["event"] == "comment_create").ok_or("comment event")?;
            assert_no_bodies(&comment_payload["related_item"])?;
            assert_eq!(comment_payload["related_item"]["id"],comment_id);
            assert_eq!(payload["event"],"page_create");
            assert_eq!(payload["url"],"https://example.test/wiki/books/hidden-parent/page/delivery-test");
            assert!(payload["text"].as_str().is_some_and(|text|text.ends_with("created page \"Delivery Test\"")));
            assert!(payload["triggered_at"].as_str().is_some_and(|time|time.ends_with('Z')));
            assert_eq!(payload["triggered_by"]["id"],1);
            assert_public_user(&payload["triggered_by"])?;
            for field in ["owned_by", "created_by", "updated_by"] {
                assert_public_user(&payload["related_item"][field])?;
                assert_eq!(payload["related_item"][field]["id"],1);
            }
            assert_no_bodies(&payload["related_item"])?;
            assert_no_bodies(&payload["related_item"]["current_revision"])?;
        }
        let hooks = WebhookRepo::new(&f.repo).list(&admin).await?;
        assert!(hooks.iter().all(|hook|hook.last_called_at.is_some()));
        assert!(hooks.iter().any(|hook|hook.name=="Fail" && hook.last_error.contains("500")));
        assert!(hooks.iter().any(|hook|hook.name=="Blocked redirect" && hook.last_error.contains("blocked IP")));
        let messages = h.mail.0.take()?;
        let mentions: Vec<_> = messages.iter().filter(|email|email.subject.contains("mentioned")).collect();
        assert_eq!(mentions.len(),1);
        assert_eq!(mentions[0].to[0].address,"mentioned@example.test");
        assert!(mentions[0].text_body.contains("Hidden Parent"));
        assert!(mentions[0].text_body.contains("hidden-parent"));
        assert!(mentions[0].text_body.contains("/wiki/my-account/notifications"));
        assert!(messages.iter().any(|email|email.to[0].address=="watcher@example.test" && email.subject.contains("New comment")));
        assert!(messages.iter().all(|email|email.to[0].address != "ignored@example.test"));
        for excluded in ["nogrant@example.test", "unreadable@example.test", admin.user().email.as_str()] {
            assert!(messages.iter().all(|email| email.to[0].address != excluded));
        }
        server.abort();
        Ok(())
    }).await
}

#[tokio::test]
async fn web_forms_enforce_methods_csrf_preferences_and_views() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "*").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Viewed Book",
                    ..Default::default()
                },
            )
            .await?;
        assert!(h.html("/settings/webhooks/create").await?.contains("page_update"));
        let denied = h
            .send(
                Method::POST,
                "/settings/webhooks/create",
                &[("cookie", &h.cookie)],
                String::new(),
            )
            .await?;
        assert_eq!(denied.status().as_u16(), 419);
        let response = h.web(Method::PATCH, "/settings/webhooks/1", &[]).await?;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET, HEAD, PUT, DELETE");
        let form = [
            ("name", "Test hook"),
            ("endpoint", "https://example.test/hook"),
            ("events[all]", "all"),
            ("events[page_create]", "page_create"),
            ("timeout", "3"),
            ("active", "false"),
        ];
        assert_eq!(
            h.web(Method::POST, "/settings/webhooks/create", &form)
                .await?
                .status(),
            StatusCode::FOUND
        );
        assert!(h.html("/settings/webhooks").await?.contains("Test hook"));
        let store = WebhookRepo::new(&f.repo);
        let webhook = store.list(&admin).await?.into_iter().next().ok_or("webhook")?;
        assert_eq!(store.events(&admin, webhook.id).await?, ["all"]);
        let edit = format!("/settings/webhooks/{}", webhook.id);
        assert!(h.html(&edit).await?.contains("Test hook"));
        assert_eq!(
            h.web(Method::PUT, &edit, &form).await?.status(),
            StatusCode::FOUND
        );
        assert!(h.html(&format!("{edit}/delete")).await?.contains("Test hook"));
        assert_eq!(
            h.web(Method::DELETE, &edit, &[]).await?.status(),
            StatusCode::FOUND
        );
        assert!(store.list(&admin).await?.is_empty());

        let shelf = f.repo.create_shelf_with_books(&admin, &ContainerInput {name:"Viewed Shelf",..Default::default()}, &[]).await?;
        let chapter = f.repo.create_chapter(&admin, book.entity.key.id, &ContainerInput {name:"Viewed Chapter",..Default::default()}).await?;
        let page = f.repo.create_page(&admin,book.entity.key.id,Some(chapter.entity.key.id),&oxshelf_core::revisions::PageInput {
            name:Some("Viewed Page"), ..Default::default()
        }).await?;
        let views = f.table("views");
        for (path, key) in [
            ("/shelves/viewed-shelf",shelf.entity.key),
            ("/books/viewed-book",book.entity.key),
            ("/books/viewed-book/chapter/viewed-chapter",chapter.entity.key),
            ("/books/viewed-book/page/viewed-page",page.entity.key),
        ] {
            for _ in 0..2 { h.html(path).await?; }
            assert_eq!(h.web(Method::HEAD, path, &[]).await?.status(),StatusCode::OK);
            let count: i32 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT views FROM {views} WHERE viewable_type=? AND viewable_id=? AND user_id=1 AND updated_at IS NOT NULL"
            ))).bind(key.kind.as_str()).bind(key.id).fetch_one(&f.pool).await?;
            assert_eq!(count,2);
        }
        oxshelf_core::collaboration::Watches::new(&f.repo)
            .set(
                &admin,
                book.entity.key,
                oxshelf_core::collaboration::WatchLevel::Updates,
            )
            .await?;
        assert!(h.html("/my-account/notifications").await?.contains("Viewed Book"));
        assert_eq!(
            h.web(
                Method::PUT,
                "/my-account/notifications",
                &[("preferences[comment-mentions]", "false")]
            )
            .await?
            .status(),
            StatusCode::FOUND
        );
        let _ = h.html("/my-account/notifications").await?;
        let missing = h.web(Method::PUT, "/my-account/notifications", &[]).await?;
        assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let empty = h.web(Method::PUT, "/my-account/notifications", &[("preferences[comment-mentions]", "")]).await?;
        assert_eq!(empty.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!h.html("/my-account/notifications").await?.contains("Notification preferences have been updated"));
        assert!(!oxshelf_core::notifications::preference(&f.repo, 1, "comment-mentions").await?);
        let trash = oxshelf_core::trash::TrashCan::new(&f.repo);
        let id = trash.soft_destroy_page(&admin,page.entity.key.id).await?;
        trash.destroy_from_deletion(&admin,id).await?;
        let audit = h.api(Method::GET,"/api/audit-log?filter[type]=page_delete",Value::Null).await?;
        assert_eq!(audit["data"][0]["detail"],"Viewed Page");
        assert!(audit["data"][0]["loggable_id"].is_null());
        assert!(audit["data"][0]["loggable_type"].is_null());
        Ok(())
    })
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn queued_mail_can_be_delivered_by_sendmail() -> Result {
    use std::os::unix::fs::PermissionsExt;
    live(|f| async move {
        let temp = tempfile::tempdir()?;
        let exe = temp.path().join("mock-sendmail");
        let capture = temp.path().join("capture");
        std::fs::write(&exe, format!("#!/bin/sh\ncat > '{}'\n", capture.display()))?;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700))?;
        let command = exe.to_str().ok_or("sendmail script path")?;
        let config = MailConfig::from_env(|key| match key {
            "MAIL_DRIVER" => Some("sendmail"),
            "MAIL_SENDMAIL_COMMAND" => Some(command),
            _ => None,
        })?;
        let h = Harness::with_transport(&f, "*", Some(config.transport()?)).await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Sendmail Book",
                    ..Default::default()
                },
            )
            .await?;
        grant_notifications(&f).await?;
        let reader = editor(&f, "Reader", "reader@example.test").await?;
        watch(&f, reader, book.entity.key, 1).await?;
        h.api(
            Method::POST,
            "/api/pages",
            json!({
                "book_id": book.entity.key.id, "name":"Sendmail Page","html":"<p>Text</p>"
            }),
        )
        .await?;
        assert_eq!(h.app.drain_jobs().await?, 1);
        let raw = std::fs::read_to_string(capture)?;
        assert!(raw.contains("Subject: New page: Sendmail Page") && raw.contains("reader@example.test"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn webhook_snapshots_keep_each_edit_and_omit_non_model_details() -> Result {
    live(|f| async move {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://localhost:{}", socket.local_addr()?.port());
        let captures = Captures(Default::default());
        let routes = Router::new()
            .route("/capture", post(collect))
            .with_state(captures.clone());
        let server = tokio::spawn(async move { axum::serve(socket, routes).await });
        let h = Harness::new(&f, &origin).await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Snapshot book",
                    ..Default::default()
                },
            )
            .await?;
        let page = h
            .api(
                Method::POST,
                "/api/pages",
                json!({
                    "book_id":book.entity.key.id, "name":"Initial Page","html":"<p>First</p>"
                }),
            )
            .await?;
        let endpoint = format!("{origin}/capture");
        h.hook(
            "Collector",
            &endpoint,
            &["page_update", "webhook_create", "api_token_create", "user_update"],
            true,
        )
        .await?;
        // Creating the collector can legitimately trigger its own webhook_create.
        h.app.drain_jobs().await?;
        captures.0.lock().map_err(|_| "capture lock")?.clear();

        let other_endpoint = "https://private.example.test/other-destination";
        h.hook("Other webhook", other_endpoint, &["page_update"], false)
            .await?;
        let response = h
            .web(
                Method::POST,
                "/api-tokens/1/create",
                &[("name", "Private token label"), ("expires_at", "2099-12-31")],
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(
            response.headers()[header::LOCATION]
                .to_str()?
                .starts_with("/wiki/api-tokens/1/")
        );
        let reader = editor(&f, "Profile reader", "profile@example.test").await?;
        h.api(
            Method::PUT,
            &format!("/api/users/{reader}"),
            json!({"name":"Public profile"}),
        )
        .await?;

        let page_id = page["id"].as_u64().ok_or("page ID")?;
        for name in ["First Edit", "Second Edit"] {
            h.api(
                Method::PUT,
                &format!("/api/pages/{page_id}"),
                json!({"name":name,"html":format!("<p>{name}</p>")}),
            )
            .await?;
        }
        assert_eq!(h.app.drain_jobs().await?, 5);
        let payloads = captures.0.lock().map_err(|_| "capture lock")?;
        let event = |name| {
            payloads
                .iter()
                .find(|p| p["event"] == name)
                .ok_or("expected event")
        };
        for (name, path) in [
            ("webhook_create", "/wiki/settings/webhooks/"),
            ("api_token_create", "/wiki/api-tokens/1/"),
        ] {
            let item = event(name)?;
            assert!(item.get("related_item").is_none());
            assert!(item["url"].as_str().is_some_and(|url| url.contains(path)));
            assert!(!item.to_string().contains(other_endpoint));
            assert!(!item.to_string().contains("Private token label"));
        }
        assert_public_user(&event("user_update")?["related_item"])?;
        let updates: Vec<_> = payloads.iter().filter(|p| p["event"] == "page_update").collect();
        assert_eq!(updates.len(), 2);
        for (index, label) in ["First Edit", "Second Edit"].into_iter().enumerate() {
            let item = &updates[index]["related_item"];
            assert_eq!(item["name"], label);
            assert_eq!(item["current_revision"]["name"], label);
            assert_no_bodies(item)?;
            assert_no_bodies(&item["current_revision"])?;
        }
        assert_ne!(
            updates[0]["related_item"]["current_revision"]["id"],
            updates[1]["related_item"]["current_revision"]["id"]
        );
        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
async fn queued_notifications_recheck_access_parents_address_and_ignore() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "*").await?;
        grant_notifications(&f).await?;
        let recipient = editor(&f, "Initial Reader", "old@example.test").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Secret Parent",
                    ..Default::default()
                },
            )
            .await?;
        let book_id = book.entity.key.id;
        let chapter = f
            .repo
            .create_chapter(
                &admin,
                book_id,
                &ContainerInput {
                    name: "Visible Chapter",
                    ..Default::default()
                },
            )
            .await?;
        watch(&f, recipient, book.entity.key, 3).await?;
        let make_page =
            |name| {
                h.api(Method::POST,"/api/pages",json!({
            "book_id":book_id, "chapter_id":chapter.entity.key.id, "name":name, "html":"<p>Text</p>"
        }))
            };
        let hidden = make_page("Hidden While Queued").await?["id"]
            .as_u64()
            .ok_or("page ID")?;
        let kept = make_page("Visible While Queued").await?["id"]
            .as_u64()
            .ok_or("page ID")?;
        let ignored = make_page("Ignored While Queued").await?["id"]
            .as_u64()
            .ok_or("page ID")?;
        let key = |id| EntityKey::new(id, EntityType::Page);
        let perms = PermissionsUpdater::new(&f.repo);
        let deny = EntityPermissionRule {
            role_id: 2,
            ..Default::default()
        };
        let allow = EntityPermissionRule {
            role_id: 2,
            view: true,
            ..Default::default()
        };
        perms
            .update_entity_permissions(&admin, key(hidden), &[deny], None)
            .await?;
        perms
            .update_entity_permissions(&admin, key(kept), &[allow], None)
            .await?;
        perms
            .update_entity_permissions(&admin, key(ignored), &[allow], None)
            .await?;
        perms
            .update_entity_permissions(&admin, chapter.entity.key, &[allow], None)
            .await?;
        watch(&f, recipient, key(kept), 2).await?;
        watch(&f, recipient, key(ignored), 0).await?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email='new@example.test' WHERE id=?"
        )))
        .bind(recipient)
        .execute(&f.pool)
        .await?;
        let jobs = f.table("jobs");
        let payloads: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!("SELECT payload FROM {jobs}")))
            .fetch_all(&f.pool)
            .await?;
        assert_eq!(payloads.len(), 3);
        for payload in payloads {
            assert!(!payload.contains("old@example.test") && !payload.contains("Secret Parent"));
        }
        assert_eq!(h.app.drain_jobs().await?, 3);
        let messages = h.mail.0.take()?;
        assert_eq!(messages.len(), 1);
        let mail = &messages[0];
        assert_eq!(mail.to[0].address, "new@example.test");
        assert!(mail.subject.contains("Visible While Queued"));
        for body in [&mail.text_body, mail.html_body.as_ref().ok_or("HTML email body")?] {
            assert!(body.contains("Visible Chapter"));
            assert!(body.contains("/wiki/books/secret-parent/page/visible-while-queued"));
        }
        watch(&f, recipient, chapter.entity.key, 2).await?;
        h.sign_in_as(&f, recipient).await?;
        let account = h.html("/my-account/notifications").await?;
        assert!(account.contains("Visible Chapter") && account.contains("Visible While Queued"));
        assert!(!account.contains("Hidden While Queued"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn publishing_draft_notifies_level_one_but_honors_direct_ignore() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "*").await?;
        grant_notifications(&f).await?;
        let reader = editor(&f, "New Content Reader", "reader@example.test").await?;
        let ignored = editor(&f, "Ignoring Reader", "ignore@example.test").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Draft Book",
                    ..Default::default()
                },
            )
            .await?;
        let draft = f.repo.create_draft_page(&admin, book.entity.key.id, None).await?;
        watch(&f, reader, book.entity.key, 1).await?;
        watch(&f, ignored, book.entity.key, 3).await?;
        watch(&f, ignored, draft.entity.key, 0).await?;
        let response = h
            .web(
                Method::POST,
                &format!("/books/draft-book/draft/{}", draft.entity.key.id),
                &[("name", "Published Draft"), ("html", "<p>Published</p>")],
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(h.app.drain_jobs().await?, 1);
        let messages = h.mail.0.take()?;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].to[0].address, "reader@example.test");
        assert!(messages[0].subject.contains("New page"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn owner_preferences_follow_transfer_and_mention_history_is_not_retroactive() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "*").await?;
        grant_notifications(&f).await?;
        let creator = editor(&f, "Original Creator", "creator@example.test").await?;
        let owner = editor(&f, "New Owner", "owner@example.test").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Owner Book",
                    ..Default::default()
                },
            )
            .await?;
        for id in [creator, owner] {
            let actor = f.repo.user_context(id).await?;
            SettingsRepo::new(&f.repo)
                .update_notification_preferences(
                    &actor,
                    &[
                        ("own-page-changes", true),
                        ("own-page-comments", true),
                        ("comment-mentions", false),
                    ],
                )
                .await?;
        }
        let creator_actor = f.repo.user_context(creator).await?;
        let page = f
            .repo
            .create_page(
                &creator_actor,
                book.entity.key.id,
                None,
                &oxshelf_core::revisions::PageInput {
                    name: Some("Transferred Page"),
                    ..Default::default()
                },
            )
            .await?;
        let page_id = page.entity.key.id;
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(&admin, page.entity.key, &[], Some(owner))
            .await?;
        h.api(
            Method::PUT,
            &format!("/api/pages/{page_id}"),
            json!({"html":"<p>Update</p>"}),
        )
        .await?;
        let mention = format!("<p><a data-mention-user-id=\"{creator}\">@Creator</a></p>");
        let comment = h
            .api(
                Method::POST,
                "/api/comments",
                json!({"page_id":page_id,"html":mention}),
            )
            .await?;
        let comment_id = comment["id"].as_u64().ok_or("comment ID")?;
        assert_eq!(h.app.drain_jobs().await?, 2);
        let emails = h.mail.0.take()?;
        assert_eq!(emails.len(), 2);
        assert!(
            emails
                .iter()
                .all(|mail| mail.to[0].address == "owner@example.test")
        );
        let update = emails
            .iter()
            .find(|mail| mail.subject.contains("Updated page"))
            .ok_or("update email")?;
        let note = "notifications for further edits to this page by the same editor";
        assert!(update.text_body.contains(note));
        assert!(update.html_body.as_ref().is_some_and(|html| html.contains(note)));
        assert!(
            emails
                .iter()
                .any(|mail| mail.subject.contains("New comment") && mail.text_body.contains("@Creator"))
        );
        let history = f.table("mention_history");
        let mentions: Vec<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT to_user_id FROM {history} WHERE mentionable_type='comment' AND mentionable_id=?"
        )))
        .bind(comment_id)
        .fetch_all(&f.pool)
        .await?;
        assert_eq!(mentions, [creator]);
        SettingsRepo::new(&f.repo)
            .update_notification_preferences(&creator_actor, &[("comment-mentions", true)])
            .await?;
        h.api(
            Method::PUT,
            &format!("/api/comments/{comment_id}"),
            json!({"html":format!("{mention}<p>Unrelated edit</p>")}),
        )
        .await?;
        assert_eq!(h.app.drain_jobs().await?, 0);
        assert!(h.mail.0.take()?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn rejected_notification_insert_rolls_back_activity_mutation_and_webhook_job() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "*").await?;
        grant_notifications(&f).await?;
        let reader = editor(&f, "Reader", "reader@example.test").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Atomic Book",
                    ..Default::default()
                },
            )
            .await?;
        watch(&f, reader, book.entity.key, 1).await?;
        h.hook(
            "Would have queued",
            "https://example.test/hook",
            &["page_create"],
            true,
        )
        .await?;
        let jobs = f.table("jobs");
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER TABLE {jobs} ADD CHECK (payload NOT LIKE '%\"kind\":\"notification\"%')"
        )))
        .execute(&f.pool)
        .await?;
        let response = h
            .send(
                Method::POST,
                "/api/pages",
                &[("authorization", &h.auth), ("content-type", "application/json")],
                json!({"book_id":book.entity.key.id,"name":"Must Roll Back","html":"<p>Text</p>"})
                    .to_string(),
            )
            .await?;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        for (table, filter) in [
            ("jobs", "1=1"),
            ("activities", "type='page_create'"),
            ("entities", "type='page'"),
        ] {
            let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {} WHERE {filter}",
                f.table(table)
            )))
            .fetch_one(&f.pool)
            .await?;
            assert_eq!(count, 0, "{table}");
        }
        Ok(())
    })
    .await
}

fn wire_attr(html: &str, name: &str) -> Result<String> {
    let (_, tail) = html
        .split_once(&format!(" {name}=\""))
        .ok_or("missing attribute")?;
    let (value, _) = tail.split_once('"').ok_or("unterminated attribute")?;
    Ok(value
        .replace("&#039;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&"))
}

async fn audit_update(
    h: &Harness,
    cookie: &str,
    csrf: &str,
    snapshot: &str,
    updates: Value,
    calls: Value,
) -> Result<Response<Body>> {
    let payload =
        json!({"_token": csrf, "components": [{"snapshot":snapshot,"updates":updates,"calls":calls}]})
            .to_string();
    h.send(
        Method::POST,
        "/wire/update",
        &[
            ("cookie", cookie),
            ("content-type", "application/json"),
            ("x-livewire", ""),
        ],
        payload,
    )
    .await
}

fn audit_call(method: &str, params: Value) -> Value {
    json!([{"method":method,"params":params}])
}

async fn audit_commit(h: &Harness, snapshot: &str, updates: Value, calls: Value) -> Result<(String, String)> {
    let response = audit_update(h, &h.cookie, CSRF, snapshot, updates, calls).await?;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "private, no-store");
    assert!(response.headers().contains_key(header::CONTENT_SECURITY_POLICY));
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    let payload: Value = serde_json::from_str(&contents(response, StatusCode::OK).await?)?;
    let component = &payload["components"][0];
    Ok((
        component["snapshot"]
            .as_str()
            .ok_or("missing next snapshot")?
            .to_owned(),
        component["effects"]["html"]
            .as_str()
            .ok_or("missing update HTML")?
            .to_owned(),
    ))
}

#[tokio::test]
async fn audit_wire_preserves_deep_links_and_updates_filters_sort_and_page() -> Result {
    live(|f| async move {
        use oxshelf_core::activity::{ActivityDetail, with_request_ip};

        let h = Harness::new(&f, "").await?;
        let mut db = oxshelf_core::db::DbPool::from(f.pool.clone()).begin_write().await?;
        with_request_ip(Some("203.0.113.42".parse()?), 2, async {
            for number in 0..101 {
                f.repo.record_activity_with_ip(
                    &mut db, 1, "page_create", ActivityDetail::Text(format!("Audit fixture {number:03}")), None
                ).await?;
            }
            f.repo.record_activity_with_ip(
                &mut db, 1, "book_create", ActivityDetail::Text("Audit book fixture".into()), None
            ).await?;
            Ok::<_, sqlx::Error>(())
        }).await?;
        db.commit().await?;

        let path = "/settings/audit?event=book_create&event=page_create&user=1&date_from=2000-01-01&date_to=2099-12-31&ip=203.0.&sort=type&order=asc&page=2";
        let html = h.html(path).await?;
        assert!(html.contains("Audit fixture 100"));
        assert!(html.contains("<title>Audit Log | "));
        assert!(!html.contains("Audit fixture 000") && !html.contains("Audit book fixture"));
        assert!(html.contains("203.0.x.x") && !html.contains("203.0.113.42"));
        let effects: Value = serde_json::from_str(&wire_attr(&html, "wire:effects")?)?;
        let snapshot = wire_attr(&html, "wire:snapshot")?;
        let mounted: Value = serde_json::from_str(&snapshot)?;
        for (key, value) in [
            ("event","page_create"), ("user","1"), ("date_from","2000-01-01"), ("date_to","2099-12-31"),
            ("ip","203.0."), ("sort","type"), ("order","asc"), ("page","2"),
        ] {
            assert_eq!(mounted["data"][key], value, "{key}");
            assert_eq!(effects["url"][key]["use"], "push", "{key}");
        }
        assert!(html.contains("wire:model.change.live=\"user\""));
        assert!(html.contains("wire:model=\"ip\""));

        let literal = h.html("/settings/audit?event=page_create&user=true").await?;
        assert!(!literal.contains("Audit fixture 000"));
        let literal_snapshot = wire_attr(&literal, "wire:snapshot")?;
        assert_eq!(serde_json::from_str::<Value>(&literal_snapshot)?["data"]["user"], "true");
        let (_, literal_update) = audit_commit(&h, &literal_snapshot, json!({}), audit_call("go_to_page", json!([1]))).await?;
        assert!(!literal_update.contains("Audit fixture 000"));

        let (snapshot, html) = audit_commit(&h, &snapshot, json!({}), audit_call("go_to_page", json!([1]))).await?;
        assert!(html.contains("Audit fixture 000") && !html.contains("Audit fixture 100"));
        assert!(html.contains("203.0.x.x") && !html.contains("203.0.113.42"));

        let (snapshot, html) = audit_commit(&h, &snapshot, json!({}), audit_call("toggle_order", json!([]))).await?;
        assert!(html.contains("Audit fixture 100") && !html.contains("Audit fixture 000"));
        let (snapshot, html) = audit_commit(&h, &snapshot, json!({}), audit_call("select_sort", json!(["created_at"]))).await?;
        assert!(html.contains("Audit fixture 100") && !html.contains("Audit fixture 000"));
        let sorted: Value = serde_json::from_str(&snapshot)?;
        assert_eq!(sorted["data"]["sort"], "created_at");
        assert_eq!(sorted["data"]["order"], "desc");

        let (snapshot, html) = audit_commit(&h, &snapshot, json!({}), audit_call("select_event", json!(["book_create"]))).await?;
        assert!(html.contains("Audit book fixture") && !html.contains("Audit fixture 100"));
        let (snapshot, html) = audit_commit(&h, &snapshot, json!({"ip":"198.51."}), audit_call("apply_filters", json!([]))).await?;
        assert!(!html.contains("Audit book fixture"));
        let (_, html) = audit_commit(&h, &snapshot, json!({"ip":"203.0.","user":"2"}), json!([])).await?;
        assert!(!html.contains("Audit book fixture"));
        Ok(())
    }).await
}

#[tokio::test]
async fn audit_wire_rechecks_both_permissions_before_updates() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let mut role = RoleInput {
            name: "Audit reviewer",
            permissions: &[Permission::SettingsManage, Permission::UsersManage],
            ..Default::default()
        };
        let role_id = repo.create_role(&admin, &role).await?.id;
        let user = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Audit reviewer",
                    email: "audit-reviewer@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[role_id],
                },
            )
            .await?;
        let h = Harness::new(&f, "").await?;
        h.sign_in_as(&f, user.id).await?;
        let snapshot = wire_attr(&h.html("/settings/audit").await?, "wire:snapshot")?;

        for grants in [&[Permission::UsersManage][..], &[Permission::SettingsManage][..]] {
            role.permissions = grants;
            repo.update_role(&admin, role_id, &role).await?;
            let response = audit_update(
                &h,
                &h.cookie,
                CSRF,
                &snapshot,
                json!({}),
                audit_call("apply_filters", json!([])),
            )
            .await?;
            let body = contents(response, StatusCode::FORBIDDEN).await?;
            assert!(!body.contains("wire:snapshot") && !body.contains("\"components\""));
            assert_eq!(
                h.web(Method::GET, "/settings/audit", &[]).await?.status(),
                StatusCode::FORBIDDEN
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audit_wire_requires_an_actor_even_with_valid_csrf() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "").await?;
        let snapshot = wire_attr(&h.html("/settings/audit").await?, "wire:snapshot")?;
        let store = FileSessions::new(h.tmp.path(), Duration::from_secs(3600));
        let wire_state = store
            .read(SESSION)?
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|session| session.get("wire").cloned())
            .unwrap_or_else(|| json!({}));
        store.write(
            SESSION,
            &serde_json::to_vec(&json!({"csrf": CSRF, "flash": {}, "old": {}, "errors": {}}))?,
        )?;

        let update = || {
            audit_update(
                &h,
                &h.cookie,
                CSRF,
                &snapshot,
                json!({}),
                audit_call("apply_filters", json!([])),
            )
        };
        let body = contents(update().await?, StatusCode::UNAUTHORIZED).await?;
        assert_eq!(
            serde_json::from_str::<Value>(&body)?,
            json!({"message": "Unauthenticated"})
        );

        SettingsRepo::new(&f.repo).set("app-public", &json!(true)).await?;
        // Without a matching session binding, the unified endpoint rejects the
        // replayed snapshot before component dispatch.
        contents(update().await?, StatusCode::from_u16(419)?).await?;
        // Even if the session binding is preserved on a guest session, the
        // component's authorization guard still denies access.
        store.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": CSRF,
                "flash": {},
                "old": {},
                "errors": {},
                "wire": wire_state
            }))?,
        )?;
        contents(update().await?, StatusCode::FORBIDDEN).await?;
        contents(
            h.web(Method::GET, "/settings/audit", &[]).await?,
            StatusCode::FORBIDDEN,
        )
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audit_wire_rejects_sessions_invalidated_during_actor_lookup() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "").await?;
        let store = FileSessions::new(h.tmp.path(), Duration::from_secs(3600));
        for cause in ["fingerprint mismatch", "password change", "MFA enforcement"] {
            h.sign_in_as(&f, 1).await?;
            let snapshot = wire_attr(&h.html("/settings/audit").await?, "wire:snapshot")?;
            match cause {
                "fingerprint mismatch" => {
                    let bytes = store.read(SESSION)?.ok_or("missing session")?;
                    let mut session: Value = serde_json::from_slice(&bytes)?;
                    session["fingerprint"] = json!("invalid fingerprint");
                    store.write(SESSION, &serde_json::to_vec(&session)?)?;
                }
                "password change" => {
                    let users = f.table("users");
                    sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
                        .bind(bcrypt::hash("changed fixture password", 4)?)
                        .execute(&f.pool)
                        .await?;
                }
                "MFA enforcement" => {
                    let roles = f.table("roles");
                    let memberships = f.table("role_user");
                    sqlx::query(AssertSqlSafe(format!(
                        "UPDATE {roles} SET mfa_enforced=1 WHERE id IN (SELECT role_id FROM {memberships} WHERE user_id=1)"
                    )))
                    .execute(&f.pool)
                    .await?;
                }
                _ => unreachable!(),
            }
            let response = audit_update(
                &h,
                &h.cookie,
                CSRF,
                &snapshot,
                json!({}),
                audit_call("apply_filters", json!([])),
            )
            .await?;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{cause}");
            let body = contents(response, StatusCode::UNAUTHORIZED).await?;
            assert_eq!(serde_json::from_str::<Value>(&body)?, json!({"message": "Unauthenticated"}), "{cause}");
            assert!(store.read(SESSION)?.is_none(), "{cause}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn shared_form_inputs_remain_unbound_on_book_screens() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Shared form fixture",
                    ..Default::default()
                },
            )
            .await?;

        let create = h.html("/create-book").await?;
        let name_field = create
            .split('<')
            .filter_map(|tag| tag.split_once('>').map(|(attributes, _)| attributes))
            .find(|tag| tag.starts_with(r#"input type="text" id="name" name="name""#))
            .ok_or("missing book name input")?;
        assert!(name_field.split_whitespace().any(|attr| attr == "autofocus"));
        assert!(!name_field.contains("wire:"));

        let permissions = h
            .html(&format!("/books/{}/permissions", book.entity.slug))
            .await?;
        assert!(
            permissions
                .contains(r#"<input refs="user-select@input" type="hidden" name="owned_by" value="1">"#)
        );
        assert!(!permissions.contains("wire:model"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audit_wire_checks_csrf_and_expires_snapshots_when_sessions_change() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "").await?;
        let snapshot = wire_attr(&h.html("/settings/audit").await?, "wire:snapshot")?;
        let calls = audit_call("apply_filters", json!([]));
        assert_eq!(
            audit_update(&h, &h.cookie, "wrong", &snapshot, json!({}), calls.clone())
                .await?
                .status()
                .as_u16(),
            419
        );

        // A second authenticated session with the same user and even the same
        // CSRF token cannot use a snapshot from the original session.
        let other_id = "cccccccccccccccccccccccccccccccccccccccc";
        let (name, _) = h.cookie.split_once('=').ok_or("cookie name")?;
        let store = FileSessions::new(h.tmp.path(), Duration::from_secs(3600));
        let admin = f.repo.session_user(1).await?.ok_or("missing session user")?;
        store.write(
            other_id,
            &serde_json::to_vec(&json!({
                "csrf":CSRF,"user_id":1,"fingerprint":admin.session_fingerprint(CSRF.as_bytes()),"flash":{},"old":{},"errors":{}
            }))?,
        )?;
        let other_cookie = format!("{name}={other_id}");
        let other = h
            .send(
                Method::GET,
                "/settings/audit",
                &[("cookie", &other_cookie)],
                String::new(),
            )
            .await?;
        contents(other, StatusCode::OK).await?;
        assert_eq!(
            audit_update(&h, &other_cookie, CSRF, &snapshot, json!({}), calls.clone())
                .await?
                .status()
                .as_u16(),
            419
        );

        assert_eq!(
            h.web(Method::POST, "/logout", &[]).await?.status(),
            StatusCode::FOUND
        );
        assert!(store.read(SESSION)?.is_none());
        assert_eq!(
            audit_update(&h, &h.cookie, CSRF, &snapshot, json!({}), calls)
                .await?
                .status()
                .as_u16(),
            419
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audit_wire_serves_only_the_mounted_csp_client_with_the_response_nonce() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, "").await?;
        let response = h.web(Method::GET, "/settings/audit", &[]).await?;
        let csp = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()?
            .to_owned();
        let script_policy = csp
            .split("; ")
            .find(|rule| rule.starts_with("script-src "))
            .ok_or("missing script-src")?;
        let nonce = script_policy
            .split_once("'nonce-")
            .and_then(|(_, tail)| tail.split_once('\''))
            .ok_or("missing script nonce")?
            .0;
        assert_eq!(
            script_policy,
            format!("script-src http: https: 'nonce-{nonce}' 'strict-dynamic'")
        );
        let html = contents(response, StatusCode::OK).await?;
        let mut wire_scripts = 0;
        for tag in html.split("<script").skip(1) {
            let (attrs, rest) = tag.split_once('>').ok_or("invalid script tag")?;
            assert!(attrs.contains("src=\"") && attrs.contains(&format!("nonce=\"{nonce}\"")));
            assert!(rest.starts_with("</script>"), "unexpected inline script");
            if attrs.contains("/wiki/wire/livewire.csp.min.js") {
                wire_scripts += 1;
                assert!(attrs.contains("integrity=\"sha384-"));
                assert!(attrs.contains("data-update-uri=\"https://example.test/wiki/wire/update\""));
                assert!(attrs.contains("data-module-url=\"https://example.test/wiki/wire\""));
            }
        }
        assert_eq!(wire_scripts, 1);
        assert!(!html.contains(" onclick=") && !html.contains(" onchange=") && !html.contains(" onsubmit="));
        let asset = h
            .send(Method::GET, "/wire/livewire.csp.min.js", &[], String::new())
            .await?;
        assert!(contents(asset, StatusCode::OK).await?.contains("the CSP build"));
        for path in ["/settings/audit", "/wire/update", "/wire/livewire.csp.min.js"] {
            let response = h
                .router
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty())?)
                .await?;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn restricted_subpage_suppresses_dispatch_mail_and_watch_pagination() -> Result {
    use oxshelf_core::revisions::PageInput;
    live(|f| async move {
        let h = Harness::new(&f, "*").await?;
        grant_notifications(&f).await?;
        let recipient = editor(&f, "Jane Van Placeholder", "book-watcher@example.test").await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Watched Handbook",
                    ..Default::default()
                },
            )
            .await?
            .entity;
        fn make(name: &str) -> PageInput<'_> {
            PageInput {
                name: Some(name),
                html: Some("<p>Example</p>"),
                ..Default::default()
            }
        }
        let parent = f
            .repo
            .create_page(&admin, book.key.id, None, &make("Restricted Branch"))
            .await?
            .entity;
        watch(&f, recipient, book.key, 3).await?;
        let create = format!("/books/{}/create-page", book.slug);
        let parent_id = parent.key.id.to_string();
        assert_eq!(
            h.web(
                Method::POST,
                &create,
                &[("parent_page", &parent_id), ("name", "Queued Descendant")]
            )
            .await?
            .status(),
            StatusCode::FOUND
        );
        let child = f
            .repo
            .visible_by_slug(&admin, EntityType::Page, "queued-descendant", Some(book.key.id))
            .await?
            .ok_or("missing child")?;
        h.api(
            Method::POST,
            "/api/comments",
            json!({"page_id":child.key.id,"html":"<p>Queued comment</p>"}),
        )
        .await?;
        let jobs = f.table("jobs");
        let jobs_count =
            || sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs}")));
        assert_eq!(jobs_count().fetch_one(&f.pool).await?, 2);

        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                parent.key,
                &[EntityPermissionRule {
                    role_id: 2,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        assert_eq!(
            h.web(
                Method::POST,
                &create,
                &[("parent_page", &parent_id), ("name", "Never Queued Descendant")]
            )
            .await?
            .status(),
            StatusCode::FOUND
        );
        h.api(
            Method::POST,
            "/api/comments",
            json!({"page_id":child.key.id,"html":"<p>Never queued comment</p>"}),
        )
        .await?;
        assert_eq!(jobs_count().fetch_one(&f.pool).await?, 2);
        assert_eq!(h.app.drain_jobs().await?, 2);
        assert!(h.mail.0.take()?.is_empty());

        for index in 0..19 {
            let name = format!("Visible Watch {index}");
            let page = f
                .repo
                .create_page(&admin, book.key.id, None, &make(&name))
                .await?;
            watch(&f, recipient, page.entity.key, 1).await?;
        }
        watch(&f, recipient, child.key, 3).await?;
        h.sign_in_as(&f, recipient).await?;
        let account = h.html("/my-account/notifications").await?;
        assert!(account.contains("Watched Handbook"));
        assert!(!account.contains("Queued Descendant") && !account.contains("?page=2"));
        let reader = f.repo.user_context(recipient).await?;
        assert_eq!(
            oxshelf_core::notifications::visible_watches(&f.repo, &reader)
                .await?
                .len(),
            20
        );
        Ok(())
    })
    .await
}
