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
    jobs::{JobQueue, JobWorker},
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    roles::RoleInput,
    ssr::SsrUrlValidator,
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
    _tmp: tempfile::TempDir,
}

impl Harness {
    async fn new(f: &Fixture, hosts: &str) -> Result<Self> {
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
        services.mail = Box::new(mail.clone());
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
            _tmp: tmp,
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
        let config = OxShelfConfig::from_pairs([("BCRYPT_ROUNDS","4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin,&ContainerInput {name:"Hidden Parent",..Default::default()}).await?;
        let book_id = book.entity.key.id;
        let role_grants = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {role_grants} (permission_id,role_id) VALUES (78,2)")))
            .execute(&f.pool).await?;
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
        permissions.update_entity_permissions(&admin, EntityKey::new(book_id, EntityType::Book), &[EntityPermissionRule {
            role_id: 2, ..Default::default()
        }], None).await?;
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
        let empty = h.html("/settings/audit?event=page_create&ip=%25").await?;
        assert!(!empty.contains("Delivery Test"));
        assert!(h.app.drain_jobs().await? >= 3);
        {
            let payloads = captures.0.lock().map_err(|_|"capture lock")?;
            assert_eq!(payloads.len(),1);
            let payload = &payloads[0];
            assert_eq!(payload["event"],"page_create");
            assert_eq!(payload["url"],"https://example.test/wiki/books/hidden-parent/page/delivery-test");
            assert!(payload["text"].as_str().is_some_and(|text|text.ends_with("created page \"Delivery Test\"")));
            assert!(payload["triggered_at"].as_str().is_some_and(|time|time.ends_with('Z')));
            assert_eq!(payload["triggered_by"]["id"],1);
            assert!(payload["triggered_by"].get("password").is_none());
            assert_eq!(payload["related_item"]["owned_by"]["id"],1);
            assert_eq!(payload["related_item"]["current_revision"]["html"],"<p>First</p>");
        }
        let hooks = WebhookRepo::new(&f.repo).list(&admin).await?;
        assert!(hooks.iter().all(|hook|hook.last_called_at.is_some()));
        assert!(hooks.iter().any(|hook|hook.name=="Fail" && hook.last_error.contains("500")));
        assert!(hooks.iter().any(|hook|hook.name=="Blocked redirect" && hook.last_error.contains("blocked IP")));
        let messages = h.mail.0.take()?;
        let mentions: Vec<_> = messages.iter().filter(|email|email.subject.contains("mentioned")).collect();
        assert_eq!(mentions.len(),1);
        assert_eq!(mentions[0].to[0].address,"mentioned@example.test");
        assert!(!mentions[0].text_body.contains("Hidden Parent"));
        assert!(!mentions[0].text_body.contains("hidden-parent"));
        assert!(mentions[0].text_body.contains("/wiki/my-account/notifications"));
        assert!(messages.iter().any(|email|email.to[0].address=="watcher@example.test" && email.subject.contains("New comment")));
        assert!(messages.iter().all(|email|email.to[0].address != "ignored@example.test" || email.subject.contains("New page")));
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
        let mail = config.transport()?;
        JobQueue::new(&f.repo)
            .enqueue_mail(config.message(
                "reader@example.test",
                "Queued delivery",
                "Fixture body".to_owned(),
            )?)
            .await?;
        let validator = SsrUrlValidator::new("*", false);
        assert_eq!(
            JobWorker::new(&f.repo, &validator, mail.as_ref())
                .drain(8)
                .await?,
            1
        );
        let raw = std::fs::read_to_string(capture)?;
        assert!(raw.contains("Subject: Queued delivery") && raw.contains("Fixture body"));
        Ok(())
    })
    .await
}
