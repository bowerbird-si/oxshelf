//! Administrative REST resources and session-backed API screens against MariaDB.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    activity::{ActivityDetail, ActivityEvent, ActivityFuture, ActivityListener, ActivityType},
    api_tokens::ApiTokenRepo,
    config::OxShelfConfig,
    entities::ContainerInput,
    permissions::{Permission, PermissionsUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    search::SearchIndex,
    settings::SettingsRepo,
    trash::TrashCan,
    users::UserInput,
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailError, MailTransport, SendFuture};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;

const BASE: &str = "https://example.test/wiki";
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADMIN_SESSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER_SESSION: &str = "cccccccccccccccccccccccccccccccccccccccc";

#[derive(Clone)]
struct AuditProbe {
    repo: Repository,
    received: Arc<Mutex<Vec<(String, String)>>>,
}

impl ActivityListener for AuditProbe {
    fn on_activity<'a>(&'a self, event: &'a ActivityEvent) -> ActivityFuture<'a> {
        Box::pin(async move {
            assert!(
                self.repo
                    .activity(event.record.id)
                    .await
                    .is_ok_and(|row| row.is_some())
            );
            if let Ok(mut received) = self.received.lock() {
                received.push((event.record.event.clone(), event.record.detail.clone()));
            }
        })
    }
}

#[derive(Default)]
struct FailOnceMail {
    attempted: AtomicBool,
    delivered: ArrayTransport,
}

impl MailTransport for FailOnceMail {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        if self.attempted.swap(true, Ordering::Relaxed) {
            self.delivered.send(message)
        } else {
            Box::pin(async { Err(MailError::Delivery) })
        }
    }
}

struct Harness {
    app: Router,
    repo: Repository,
    auth: String,
    dir: tempfile::TempDir,
    audit: AuditProbe,
}

impl Harness {
    async fn new(fixture: &Fixture) -> Result<Self> {
        Self::with_mail(fixture, Box::new(ArrayTransport::default())).await
    }

    async fn with_mail(fixture: &Fixture, mail: Box<dyn MailTransport>) -> Result<Self> {
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", BASE),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let audit = AuditProbe {
            repo: fixture.repo.clone(),
            received: Arc::default(),
        };
        let repo = fixture
            .repo
            .clone()
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex)
            .with_activity_listener(audit.clone());
        let users = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture session password", 4)?)
            .execute(&fixture.pool)
            .await?;
        let auth = authorization(&repo, 1).await?;
        let dir = tempfile::tempdir()?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        services.mail = mail;
        services.sessions = Box::new(FileSessions::new(dir.path(), Duration::from_secs(3600)));
        fixture.install_oxshelf().await?;
        let app = web_router(WebApp::new(config, repo.clone(), services, root)?);
        let harness = Self {
            app,
            repo,
            auth,
            dir,
            audit,
        };
        harness.session(ADMIN_SESSION, 1).await?;
        Ok(harness)
    }

    async fn assert_audit(&self, kind: &str, detail: String) -> Result {
        let path = format!("/api/audit-log?filter[type]={kind}");
        let audit = self.api(Method::GET, &path, None, 200).await?;
        let rows = audit["data"].as_array().ok_or("missing audit entries")?;
        assert!(
            rows.iter().any(|row| row["detail"] == detail
                && row["type"] == kind
                && row["loggable_id"].is_null()
                && row["loggable_type"].is_null()
                && row["user_id"] == 1),
            "missing {kind} with detail {detail}: {rows:?}"
        );
        assert!(
            self.audit
                .received
                .lock()
                .map_err(|_| "audit probe poisoned")?
                .contains(&(kind.to_owned(), detail))
        );
        Ok(())
    }

    async fn session(&self, session: &str, user: u32) -> Result {
        let user = self
            .repo
            .session_user(user)
            .await?
            .ok_or("missing session user")?;
        let store = FileSessions::new(self.dir.path(), Duration::from_secs(3600));
        store.write(
            session,
            &serde_json::to_vec(&json!({
                "csrf":CSRF,"user_id":user.id(),"fingerprint":user.session_fingerprint(CSRF.as_bytes()),
                "flash":{},"old":{},"errors":{},
            }))?,
        )?;
        Ok(())
    }

    async fn api_as(
        &self,
        auth: &str,
        method: Method,
        path: &str,
        data: Option<Value>,
    ) -> Result<Response<Body>> {
        // Match `oxshelf_core::api_tokens`'s 4-slot process-wide bcrypt verification limit so
        // parallel integration tests in this binary never trip 429 against each other.
        static TEST_API_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
        let _permit = TEST_API_SLOTS.acquire().await?;
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/wiki{path}"))
            .header(header::AUTHORIZATION, auth);
        let body = if let Some(data) = data {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(data.to_string())
        } else {
            Body::empty()
        };
        Ok(self.app.clone().oneshot(request.body(body)?).await?)
    }

    async fn api(&self, method: Method, path: &str, data: Option<Value>, status: u16) -> Result<Value> {
        api_json(self.api_as(&self.auth, method, path, data).await?, status, path).await
    }

    async fn web(
        &self,
        session: &str,
        method: Method,
        path: &str,
        form: Option<&str>,
    ) -> Result<Response<Body>> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/wiki{path}"))
            .header("x-csrf-token", CSRF)
            .header(header::COOKIE, format!("oxshelf_session={session}"));
        let body = if let Some(form) = form {
            request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Body::from(format!("_token={CSRF}&{form}"))
        } else {
            Body::empty()
        };
        Ok(self.app.clone().oneshot(request.body(body)?).await?)
    }

    async fn user(&self, name: &str, grants: &[Permission]) -> Result<(u32, u32)> {
        let admin = self.repo.user_context(1).await?;
        let role = self
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name,
                    permissions: grants,
                    ..Default::default()
                },
            )
            .await?;
        let user = self
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name,
                    email: &format!("{name}@example.test"),
                    password: Some("fixture password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        Ok((user.id, role.id))
    }
}

async fn authorization(repo: &Repository, user: u32) -> Result<String> {
    let actor = repo.user_context(user).await?;
    let token = ApiTokenRepo::new(repo)
        .create(&actor, user, "fixture client", None)
        .await?;
    Ok(format!("Token {}:{}", token.token.token_id, token.secret))
}

async fn api_json(response: Response<Body>, status: u16, path: &str) -> Result<Value> {
    let actual = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await?;
    assert_eq!(
        actual.as_u16(),
        status,
        "{path}: {}",
        String::from_utf8_lossy(&body)
    );
    if status == 204 {
        assert!(body.is_empty());
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&body)?)
}

async fn html(response: Response<Body>) -> Result<String> {
    let status = response.status();
    let body = String::from_utf8(to_bytes(response.into_body(), 2 * 1024 * 1024).await?.to_vec())?;
    assert_eq!(status, 200, "{}", body.chars().take(500).collect::<String>());
    Ok(body)
}

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        description_html: "Documentation",
        ..Default::default()
    }
}

#[tokio::test]
async fn roles_and_users_list_validate_and_apply_partial_changes() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let invalid = h
            .api(
                Method::POST,
                "/api/roles",
                Some(json!({"mfa_enforced":[],"description":"x".repeat(181)})),
                422,
            )
            .await?;
        assert_eq!(
            invalid["error"]["validation"]["display_name"],
            json!(["The display name field is required."])
        );
        assert!(invalid["error"]["validation"]["description"].is_array());
        let role = h.api(Method::POST,"/api/roles",Some(json!({
            "display_name":"Contributors","description":"maintains docs","external_auth_id":"team-edit",
            "mfa_enforced":false,"permissions":["page-view-all","book-view-all","not-a-grant"],
        })),200).await?;
        let role_id = role["id"].as_u64().ok_or("missing role id")?;
        let role_path = format!("/api/roles/{role_id}");
        h.assert_audit("role_create", format!("({role_id}) Contributors"))
            .await?;
        assert_eq!(role["permissions"], json!(["book-view-all", "page-view-all"]));
        let updated = h
            .api(
                Method::PUT,
                &role_path,
                Some(json!({"description":"revised","display_name":"Contributor Team"})),
                200,
            )
            .await?;
        assert_eq!(updated["permissions"], role["permissions"]);
        assert_eq!(updated["external_auth_id"], "team-edit");
        h.assert_audit("role_update", format!("({role_id}) Contributor Team"))
            .await?;

        let user = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({
                    "name":"Contributor", "email":"contributor@example.test","language":"it",
                    "external_auth_id":"external-account","roles":[role_id],"password":"fixture-password",
                })),
                200,
            )
            .await?;
        let user_id = u32::try_from(user["id"].as_u64().ok_or("missing user id")?)?;
        let user_path = format!("/api/users/{user_id}");
        h.assert_audit("user_create", format!("({user_id}) Contributor"))
            .await?;
        assert_eq!(user["profile_url"], format!("{BASE}/user/contributor"));
        assert_eq!(user["edit_url"], format!("{BASE}/settings/users/{user_id}"));
        assert_eq!(user["roles"][0]["id"], role_id);
        assert!(user.get("password").is_none());
        assert_eq!(
            SettingsRepo::new(&h.repo).get_user(user_id, "language").await?,
            "it"
        );
        let body = h.api(Method::GET, &user_path, None, 200).await?;
        assert_eq!(body["external_auth_id"], "external-account");
        let updated = h
            .api(
                Method::PUT,
                &user_path,
                Some(json!({"name":"Handbook Editor"})),
                200,
            )
            .await?;
        assert_eq!(updated["email"], "contributor@example.test");
        assert_eq!(updated["roles"], user["roles"]);
        h.assert_audit("user_update", format!("({user_id}) Handbook Editor"))
            .await?;
        let duplicate = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({"name":"Another","email":"contributor@example.test"})),
                422,
            )
            .await?;
        assert_eq!(
            duplicate["error"]["validation"]["email"][0],
            "The email has already been taken."
        );
        let invite = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({"name":"Invitee","email":"invitee@example.test","send_invite":1})),
                200,
            )
            .await?;
        let invitee = h
            .repo
            .user(u32::try_from(invite["id"].as_u64().ok_or("missing invitee id")?)?)
            .await?
            .ok_or("missing invitee")?;
        assert!(h.repo.invitation_pending(&invitee).await?);

        let role = h.api(Method::GET, &role_path, None, 200).await?;
        assert_eq!(
            role["users"][0],
            json!({"id":user_id,"name":"Handbook Editor","slug":"handbook-editor"})
        );
        let roles = h
            .api(
                Method::GET,
                "/api/roles?filter[display_name:like]=Contrib%25&count=1",
                None,
                200,
            )
            .await?;
        assert_eq!(roles["total"], 1);
        assert_eq!(roles["data"][0]["users_count"], 1);
        let users = h
            .api(
                Method::GET,
                "/api/users?filter[external_auth_id]=external-account",
                None,
                200,
            )
            .await?;
        assert_eq!(users["total"], 1);
        assert_eq!(users["data"][0]["id"], user_id);

        let blocked = h.api(Method::DELETE, "/api/users/1", None, 500).await?;
        assert_eq!(blocked["error"]["message"], "You cannot delete the only admin");
        h.api(Method::DELETE, "/api/roles/1", None, 500).await?;
        let invalid = h
            .api(
                Method::DELETE,
                &format!("{user_path}?migrate_ownership_id=0"),
                None,
                422,
            )
            .await?;
        assert!(invalid["error"]["validation"]["migrate_ownership_id"].is_array());
        h.api(
            Method::DELETE,
            &format!("{user_path}?migrate_ownership_id=1"),
            None,
            204,
        )
        .await?;
        h.assert_audit("user_delete", format!("({user_id}) Handbook Editor"))
            .await?;
        h.api(Method::DELETE, &role_path, None, 204).await?;
        h.assert_audit("role_delete", format!("({role_id}) Contributor Team"))
            .await?;
        h.api(Method::GET, &role_path, None, 404).await?;
        let method = h
            .api_as(&h.auth, Method::PATCH, "/api/users", Some(json!({})))
            .await?;
        assert_eq!(method.status(), 405);
        assert_eq!(method.headers()[header::ALLOW], "GET, HEAD, POST");
        let (manager, _) = h
            .user(
                "AccountManager",
                &[Permission::AccessApi, Permission::UsersManage],
            )
            .await?;
        let manager = authorization(&h.repo, manager).await?;
        assert_eq!(
            h.api_as(
                &manager,
                Method::PUT,
                "/api/users/1",
                Some(json!({"name":"Blocked"}))
            )
            .await?
            .status(),
            403
        );
        assert_eq!(
            h.api_as(
                &manager,
                Method::POST,
                "/api/users",
                Some(json!({
                    "name":"Blocked","email":"blocked@example.test","roles":[1]
                }))
            )
            .await?
            .status(),
            403
        );
        assert_eq!(
            h.api_as(&manager, Method::GET, "/api/audit-log", None)
                .await?
                .status(),
            403
        );
        let protected = h
            .api(
                Method::PUT,
                "/api/roles/1",
                Some(json!({"permissions":["access-api"]})),
                200,
            )
            .await?;
        assert_eq!(
            protected["permissions"],
            json!([
                "access-api",
                "restrictions-manage-all",
                "restrictions-manage-own",
                "settings-manage",
                "user-roles-manage",
                "users-manage"
            ])
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn role_listing_defaults_to_display_name_across_pages() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        for name in ["Team Zulu", "Team Alpha"] {
            h.api(
                Method::POST,
                "/api/roles",
                Some(json!({"display_name":name})),
                200,
            )
            .await?;
        }
        for (offset, name) in [(0, "Team Alpha"), (1, "Team Zulu")] {
            let path = format!("/api/roles?filter[display_name:like]=Team%20%25&count=1&offset={offset}");
            let page = h.api(Method::GET, &path, None, 200).await?;
            assert_eq!(page["total"], 2);
            assert_eq!(page["data"].as_array().map(Vec::len), Some(1));
            assert_eq!(page["data"][0]["display_name"], name);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn user_invitation_delivery_failure_rolls_back_and_can_be_retried() -> Result {
    live(|f| async move {
        let h = Harness::with_mail(&f, Box::new(FailOnceMail::default())).await?;
        let data = json!({"name":"Invite Retry","email":"retry@example.test","send_invite":true});
        h.api(Method::POST, "/api/users", Some(data.clone()), 500).await?;
        let users = h
            .api(
                Method::GET,
                "/api/users?filter[email]=retry%40example.test",
                None,
                200,
            )
            .await?;
        assert_eq!(users, json!({"data":[],"total":0}));
        let invites = f.table("user_invites");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {invites}")))
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(count, 0);
        let audit = h
            .api(Method::GET, "/api/audit-log?filter[type]=user_create", None, 200)
            .await?;
        assert_eq!(audit, json!({"data":[],"total":0}));
        assert!(
            h.audit
                .received
                .lock()
                .map_err(|_| "audit probe poisoned")?
                .iter()
                .all(|(event, _)| event != ActivityType::USER_CREATE)
        );

        let retry = h.api(Method::POST, "/api/users", Some(data), 200).await?;
        let id = u32::try_from(retry["id"].as_u64().ok_or("missing user id")?)?;
        let user = h.repo.user(id).await?.ok_or("missing retry user")?;
        assert!(h.repo.invitation_pending(&user).await?);
        h.assert_audit("user_create", format!("({id}) Invite Retry"))
            .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn user_list_and_detail_use_mounted_avatar_thumbnails() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let (id, _) = h.user("AvatarReader", &[]).await?;
        let path = format!("/api/users/{id}");
        let default = h.api(Method::GET, &path, None, 200).await?;
        assert_eq!(default["avatar_url"], format!("{BASE}/user_avatar.png"));

        let images = f.table("images");
        let avatar = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images}(name,path,url,type) VALUES ('Portrait',?,?,'user')"
        )))
        .bind("/uploads/images/user/2026-12/portrait.jpg")
        .bind("https://old.example.test/uploads/images/user/2026-12/portrait.jpg")
        .execute(&f.pool)
        .await?
        .last_insert_id();
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET image_id=? WHERE id=?")))
            .bind(avatar)
            .bind(id)
            .execute(&f.pool)
            .await?;
        let expected = format!("{BASE}/uploads/images/user/2026-12/thumbs-50-50/portrait.jpg");
        let user = h.api(Method::GET, &path, None, 200).await?;
        assert_eq!(user["avatar_url"], expected);
        let users = h
            .api(Method::GET, &format!("/api/users?filter[id]={id}"), None, 200)
            .await?;
        assert_eq!(users["total"], 1);
        assert_eq!(users["data"][0]["avatar_url"], expected);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn search_and_tag_aggregates_enforce_visibility_and_scope() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = h.repo.user_context(1).await?;
        let (reader, role) = h.user("Reader",&[Permission::AccessApi,Permission::PageViewAll,Permission::BookViewAll,Permission::ChapterViewAll]).await?;
        let reader_auth = authorization(&h.repo,reader).await?;
        let book = h.repo.create_book(&admin,&container("Field Manual")).await?.entity;
        let chapter = h.repo.create_chapter(&admin,book.key.id,&container("Needle Chapter")).await?.entity;
        let page = h.repo.create_page(&admin,book.key.id,Some(chapter.key.id),&PageInput {
            name:Some("Needle Page"),html:Some("<p>Needle &lt;literal&gt;</p>"),..Default::default()
        }).await?.entity;
        let hidden = h.repo.create_page(&admin,book.key.id,None,&PageInput {
            name:Some("Needle Secret"),..Default::default()
        }).await?.entity;
        let tag_table = f.table("tags");
        for (page_id, tag_value) in [(page.key.id,"public"),(hidden.key.id,"secret")] {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {tag_table}(entity_id,entity_type,name,value,`order`) VALUES (?,'page','Topic',?,0)")))
                .bind(page_id).bind(tag_value).execute(&f.pool).await?;
        }
        let hidden_path = format!("/api/content-permissions/page/{}",hidden.key.id);
        h.api(Method::PUT,&hidden_path,Some(json!({"role_permissions":[
            {"role_id":role,"view":false,"create":false,"update":false,"delete":false}
        ]})),200).await?;
        let search = |path| h.api_as(&reader_auth,Method::GET,path,None);
        let results = api_json(search("/api/search?query=Needle").await?,200,"search").await?;
        assert_eq!(results["total"],2);
        let page_row = results["data"].as_array().and_then(|rows| rows.iter().find(|row| row["type"]=="page")).ok_or("missing page")?;
        assert_eq!(page_row["preview_html"]["name"],"<strong>Needle</strong> Page");
        assert!(page_row["preview_html"]["content"].as_str().is_some_and(|html| html.contains("&lt;literal&gt;")));
        assert_eq!(page_row["url"],format!("{BASE}/books/field-manual/page/needle-page"));
        assert_eq!(page_row["book"]["id"],book.key.id);
        assert_eq!(page_row["chapter"]["id"],chapter.key.id);
        assert_eq!(page_row["tags"],json!([{"name":"Topic","value":"public","order":0}]));

        for (kind,id,total) in [("book",book.key.id,2),("chapter",chapter.key.id,1)] {
            let path = format!("/api/search/{kind}/{id}?query=Needle&count=1");
            let body = api_json(h.api_as(&reader_auth,Method::GET,&path,None).await?,200,&path).await?;
            assert_eq!(body["total"],total);
            assert_eq!(body["data"].as_array().map(Vec::len),Some(1));
        }
        let invalid = api_json(search("/api/search?page=0&count=101").await?,422,"search validation").await?;
        for key in ["query","count","page"] {
            assert!(invalid["error"]["validation"][key].is_array());
        }
        let tags = api_json(search("/api/tags/names?filter[name:like]=Top%25").await?,200,"tag names").await?;
        assert_eq!(tags,json!({"total":1,"data":[{"name":"Topic","values":1,"usages":1,
            "page_count":1,"chapter_count":0,"book_count":0,"shelf_count":0}]}));
        let values = api_json(search("/api/tags/values-for-name?name=Topic&filter[value]=public").await?,200,"tag values").await?;
        assert_eq!(values["data"][0]["value"],"public");
        assert_eq!(values["total"],1);
        assert_eq!(search("/api/tags/values-for-name").await?.status(),422);

        let restrictions = |view| Some(json!({"role_permissions":[
            {"role_id":role,"view":view,"create":false,"update":false,"delete":false}
        ]}));
        for key in [book.key, chapter.key] {
            let path = format!("/api/content-permissions/{}/{}", key.kind.as_str(), key.id);
            h.api(Method::PUT, &path, restrictions(false), 200).await?;
        }
        for (kind, id) in [("book",book.key.id),("chapter",chapter.key.id),("book",999_999),("chapter",999_999)] {
            let path = format!("/api/search/{kind}/{id}?query=Needle");
            let body = api_json(h.api_as(&reader_auth,Method::GET,&path,None).await?,200,&path).await?;
            assert_eq!(body, json!({"data":[],"total":0}), "{path}");
        }
        let path = format!("/api/content-permissions/page/{}", page.key.id);
        h.api(Method::PUT, &path, restrictions(true), 200).await?;
        for path in [
            "/api/search?query=Needle".to_owned(),
            format!("/api/search/book/{}?query=Needle", book.key.id),
            format!("/api/search/chapter/{}?query=Needle", chapter.key.id)
        ] {
            let body = api_json(h.api_as(&reader_auth,Method::GET,&path,None).await?,200,&path).await?;
            assert_eq!(body["total"], 1);
            assert_eq!(body["data"][0]["id"], page.key.id);
            assert_eq!(body["data"][0]["type"], "page");
            assert!(body["data"][0].get("book").is_none());
            assert!(body["data"][0].get("chapter").is_none());
            assert_eq!(body["data"][0]["url"], format!("{BASE}/books/field-manual/page/needle-page"));
        }
        let path = format!("/api/content-permissions/chapter/{}", chapter.key.id);
        h.api(Method::PUT, &path, restrictions(true), 200).await?;
        let results = api_json(search("/api/search?query=%22Needle%20Chapter%22").await?,200,"chapter search").await?;
        assert_eq!(results["total"], 1);
        assert_eq!(results["data"][0]["id"], chapter.key.id);
        assert_eq!(results["data"][0]["type"], "chapter");
        assert!(results["data"][0].get("book").is_none());
        Ok(())
    }).await
}

#[tokio::test]
async fn content_permissions_and_recycle_bin_keep_domain_guards() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = h.repo.user_context(1).await?;
        let (reader, role) = h.user("Operator",&[Permission::AccessApi,Permission::BookViewAll,Permission::UsersManage,Permission::SettingsManage]).await?;
        let reader_auth = authorization(&h.repo,reader).await?;
        let book = h.repo.create_book(&admin,&container("Retention")).await?.entity;
        let page = h.repo.create_page(&admin,book.key.id,None,&PageInput {name:Some("Discard"),..Default::default()}).await?.entity;
        let path = format!("/api/content-permissions/book/{}",book.key.id);
        let initial = h.api(Method::GET,&path,None,200).await?;
        assert_eq!(initial["fallback_permissions"],json!({"inheriting":true,"view":null,"create":null,"update":null,"delete":null}));
        let set = h.api(Method::PUT,&path,Some(json!({
            "owner_id":reader,
            "role_permissions":[{"role_id":role,"view":true,"create":false,"update":false,"delete":false}],
            "fallback_permissions":{"inheriting":false,"view":false,"create":false,"update":false,"delete":false},
        })),200).await?;
        assert_eq!(set["owner"]["id"],reader);
        assert_eq!(set["role_permissions"][0]["role"]["display_name"],"Operator");
        assert_eq!(set["fallback_permissions"]["view"],false);
        let clear = h.api(Method::PUT,&path,Some(json!({"fallback_permissions":null})),200).await?;
        assert_eq!(clear["role_permissions"],set["role_permissions"]);
        assert_eq!(clear["fallback_permissions"],initial["fallback_permissions"]);
        let rules = PermissionsUpdater::new(&h.repo).entity_rules(&admin,book.key).await?;
        assert_eq!(rules.len(),1);
        let permission_error = api_json(h.api_as(&reader_auth,Method::GET,&path,None).await?,403,&path).await?;
        assert_eq!(permission_error["error"]["message"],"You do not have permission to perform the requested action.");
        assert_eq!(h.api_as(&reader_auth,Method::GET,"/api/recycle-bin",None).await?.status(),403);

        let trash = TrashCan::new(&h.repo);
        let deletion = trash.soft_destroy_page(&admin,page.key.id).await?;
        let list = h.api(Method::GET,"/api/recycle-bin?filter[deletable_type]=page",None,200).await?;
        assert_eq!(list["total"],1);
        assert_eq!(list["data"][0]["deletable"]["parent"]["name"],"Retention");
        let result = h.api(Method::PUT,&format!("/api/recycle-bin/{deletion}"),None,200).await?;
        assert_eq!(result,json!({"restore_count":1}));
        let page_deletion = trash.soft_destroy_page(&admin,page.key.id).await?;
        let deletion = trash.soft_destroy_book(&admin,book.key.id).await?;
        let result = h.api(Method::PUT,&format!("/api/recycle-bin/{page_deletion}"),None,200).await?;
        assert_eq!(result,json!({"restore_count":0}));
        let entities = f.table("entities");
        let trashed: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT deleted_at IS NOT NULL FROM {entities} WHERE id=? AND type='page'"
        ))).bind(page.key.id).fetch_one(&f.pool).await?;
        assert!(trashed);
        let list = h.api(Method::GET,"/api/recycle-bin",None,200).await?;
        assert_eq!(list["total"],1);
        assert_eq!(list["data"][0]["id"],deletion);
        assert_eq!(list["data"][0]["deletable"]["pages_count"],1);
        assert_eq!(list["data"][0]["deletable"]["chapters_count"],0);
        let result = h.api(Method::DELETE,&format!("/api/recycle-bin/{deletion}"),None,200).await?;
        assert_eq!(result,json!({"delete_count":2}));
        h.assert_audit("recycle_bin_destroy", format!("Deletion ({deletion}) for book ({}) Retention",book.key.id)).await?;

        let mut tx = oxshelf_core::db::DbPool::from(f.pool.clone()).begin_write().await?;
        h.repo.record_activity_with_ip(&mut tx,1,ActivityType::AUTH_LOGIN,ActivityDetail::Text("Log in".into()),Some("203.0.113.0")).await?;
        tx.commit().await?;
        let audit = api_json(h.api_as(&reader_auth,Method::GET,"/api/audit-log?filter[type]=auth_login",None).await?,200,"audit").await?;
        assert_eq!(audit["total"],1);
        assert_eq!(audit["data"][0]["ip"],"203.0.113.0");
        assert_eq!(audit["data"][0]["user"]["id"],1);
        Ok(())
    }).await
}

#[tokio::test]
async fn docs_and_token_ui_follow_the_mount_and_show_the_secret_once() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let docs = h.api(Method::GET, "/api/docs.json", None, 200).await?;
        let groups = docs.as_object().ok_or("missing endpoint groups")?;
        let rows: Vec<_> = groups.values().filter_map(Value::as_array).flatten().collect();
        assert_eq!(rows.len(), 82);
        assert_eq!(
            rows.iter()
                .filter(|row| row["uri"].as_str().is_some_and(|uri| uri.contains("/export/")))
                .count(),
            15
        );
        assert_eq!(docs["docs"][0]["name"], "docs-display");
        let imports = docs["imports"].as_array().ok_or("missing import endpoints")?;
        assert_eq!(
            imports
                .iter()
                .filter_map(|row| row["name"].as_str())
                .collect::<Vec<_>>(),
            [
                "imports-list",
                "imports-create",
                "imports-read",
                "imports-run",
                "imports-delete"
            ]
        );
        let response = h.web(ADMIN_SESSION, Method::GET, "/api", None).await?;
        assert_eq!(response.headers()[header::LOCATION], "/wiki/api/docs");
        let page = html(h.web(ADMIN_SESSION, Method::GET, "/api/docs", None).await?).await?;
        let docs_page = crate::inertia_test::parse_page(&page).ok_or("expected Inertia ApiDocs/Index")?;
        assert_eq!(docs_page["component"], "ApiDocs/Index");
        assert!(
            docs_page["props"]["getting_started_sections"]
                .as_array()
                .is_some_and(|s| !s.is_empty()),
            "docs missing getting_started_sections"
        );
        let docs_props_str = docs_page["props"].to_string();
        for text in [
            "Authentication",
            "Show a JSON view of the API docs data.",
            "/wiki/api/docs.json",
            "content-permissions-update",
            "imports-list",
        ] {
            assert!(docs_props_str.contains(text), "docs missing {text}");
        }
        for path in ["/api", "/api/docs", "/api/docs/download"] {
            let response = h.web(ADMIN_SESSION, Method::POST, path, None).await?;
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
        }
        for (ext, path) in [
            ("html", "/api/docs/download"),
            ("json", "/api/docs/download?format=json"),
        ] {
            let download = h.web(ADMIN_SESSION, Method::GET, path, None).await?;
            assert_eq!(
                download.headers()[header::CONTENT_TYPE],
                "application/octet-stream"
            );
            assert_eq!(
                download.headers()[header::CONTENT_DISPOSITION],
                format!("attachment; filename*=UTF-8''oxshelf-api-docs.{ext}")
            );
            let body = html(download).await?;
            assert!(body.contains("Getting Started"));
            assert!(!body.contains("Jump To Section"));
            if ext == "json" {
                assert!(serde_json::from_str::<Value>(&body)?["getting-started-guide"].is_string());
            }
        }

        let create = html(
            h.web(
                ADMIN_SESSION,
                Method::GET,
                "/api-tokens/1/create?context=my-account",
                None,
            )
            .await?,
        )
        .await?;
        assert!(create.contains("/wiki/my-account/auth#api_tokens"));
        let response = h
            .web(
                ADMIN_SESSION,
                Method::POST,
                "/api-tokens/1/create",
                Some("name=Test+Token&expires_at=2090-01-02"),
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        let location = response.headers()[header::LOCATION]
            .to_str()?
            .strip_prefix("/wiki")
            .ok_or("missing mount")?
            .to_owned();
        let token_id: u32 = location.rsplit('/').next().ok_or("missing token id")?.parse()?;
        let store = FileSessions::new(h.dir.path(), Duration::from_secs(3600));
        let session: Value = serde_json::from_slice(&store.read(ADMIN_SESSION)?.ok_or("missing session")?)?;
        let secret = session["flash"][format!("api-token-secret:{token_id}")]
            .as_str()
            .ok_or("missing flashed secret")?;
        assert_eq!(secret.len(), 32);
        let head = h.web(ADMIN_SESSION, Method::HEAD, &location, None).await?;
        assert_eq!(head.status(), 200);
        let first = html(h.web(ADMIN_SESSION, Method::GET, &location, None).await?).await?;
        assert!(first.contains(secret));
        let second = html(h.web(ADMIN_SESSION, Method::GET, &location, None).await?).await?;
        assert!(!second.contains(secret));
        assert!(second.contains("2090-01-02"));
        let update = h
            .web(
                ADMIN_SESSION,
                Method::POST,
                &location,
                Some("_method=put&name=Edited+Token"),
            )
            .await?;
        assert_eq!(update.status(), 302);
        for path in ["/settings/users/1", "/my-account/auth"] {
            let listing = html(h.web(ADMIN_SESSION, Method::GET, path, None).await?).await?;
            assert!(listing.contains("Edited Token"), "{path} missing token");
            assert!(!listing.contains(secret));
        }

        let (manager, _) = h
            .user("Manager", &[Permission::AccessApi, Permission::UsersManage])
            .await?;
        h.session(OTHER_SESSION, manager).await?;
        for (method, path, form) in [
            (Method::GET, "/api-tokens/1/create".to_owned(), None),
            (Method::GET, location.clone(), None),
            (Method::POST, location.clone(), Some("_method=delete")),
            (Method::GET, "/api-tokens/2/create".to_owned(), None),
        ] {
            assert_eq!(h.web(OTHER_SESSION, method, &path, form).await?.status(), 403);
        }
        let settings = html(
            h.web(OTHER_SESSION, Method::GET, "/settings/users/1", None)
                .await?,
        )
        .await?;
        assert!(!settings.contains("Edited Token"));
        authorization(&h.repo, manager).await?;
        let (manage_only, _) = h.user("ManageOnly", &[Permission::UsersManage]).await?;
        h.session(OTHER_SESSION, manage_only).await?;
        assert_eq!(
            h.web(OTHER_SESSION, Method::GET, "/api/docs", None)
                .await?
                .status(),
            403
        );
        let denied_create = format!("/api-tokens/{manager}/create");
        assert_eq!(
            h.web(OTHER_SESSION, Method::GET, &denied_create, None)
                .await?
                .status(),
            403
        );
        let managed_user = html(
            h.web(
                OTHER_SESSION,
                Method::GET,
                &format!("/settings/users/{manager}"),
                None,
            )
            .await?,
        )
        .await?;
        assert!(managed_user.contains("fixture client"));
        assert!(!managed_user.contains("Create Token"));
        let confirm = html(
            h.web(ADMIN_SESSION, Method::GET, &format!("{location}/delete"), None)
                .await?,
        )
        .await?;
        assert!(confirm.contains("Edited Token"));
        let confirmation = format!("{location}/delete");
        for (method, path, allow) in [
            (Method::DELETE, confirmation.as_str(), "GET, HEAD"),
            (Method::POST, location.as_str(), "GET, HEAD, PUT, DELETE"),
            (Method::DELETE, "/api-tokens/1/create", "GET, HEAD, POST"),
        ] {
            let response = h.web(ADMIN_SESSION, method, path, None).await?;
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(response.headers()[header::ALLOW], allow);
        }
        let response = h.web(ADMIN_SESSION, Method::DELETE, &location, None).await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/wiki/my-account/auth#api_tokens"
        );
        assert_eq!(
            h.web(ADMIN_SESSION, Method::GET, &location, None).await?.status(),
            404
        );
        Ok(())
    })
    .await
}

/// Regression test for M5 Astra gate #1: the admin users API MUST NOT trim `external_auth_id`,
/// preserving exact bytes (distinct trailing spaces) and rejecting whitespace-only bindings.
#[tokio::test]
async fn admin_api_users_preserves_exact_external_auth_id_and_rejects_blank() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;

        // Create user A bound to exact "alice".
        let alice = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({
                    "name": "Alice",
                    "email": "alice@example.test",
                    "external_auth_id": "alice",
                    "password": "fixture-password",
                })),
                200,
            )
            .await?;
        assert_eq!(alice["external_auth_id"], "alice");

        // Create user B bound to exact "alice " (trailing space MUST NOT be trimmed to "alice").
        let alice_space = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({
                    "name": "Alice Space",
                    "email": "alice-space@example.test",
                    "external_auth_id": "alice ",
                    "password": "fixture-password",
                })),
                200,
            )
            .await?;
        assert_eq!(alice_space["external_auth_id"], "alice ");
        let alice_space_id = u32::try_from(alice_space["id"].as_u64().ok_or("missing alice_space id")?)?;

        // Duplicate exact "alice " is rejected with 422.
        let dup = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({
                    "name": "Alice Space Dup",
                    "email": "alice-space-dup@example.test",
                    "external_auth_id": "alice ",
                    "password": "fixture-password",
                })),
                422,
            )
            .await?;
        assert_eq!(
            dup["error"]["validation"]["external_auth_id"][0],
            "The external auth id has already been taken."
        );

        // Whitespace-only external_auth_id on POST is rejected (never trimmed to "").
        let blank_post = h
            .api(
                Method::POST,
                "/api/users",
                Some(json!({
                    "name": "Blank Post",
                    "email": "blank-post@example.test",
                    "external_auth_id": "   ",
                    "password": "fixture-password",
                })),
                422,
            )
            .await?;
        assert_eq!(
            blank_post["error"]["validation"]["external_auth_id"][0],
            "The external auth id cannot be blank."
        );

        // Whitespace-only external_auth_id on PUT is rejected (never trimmed to "").
        let user_path = format!("/api/users/{alice_space_id}");
        let blank_put = h
            .api(
                Method::PUT,
                &user_path,
                Some(json!({ "external_auth_id": " \t " })),
                422,
            )
            .await?;
        assert_eq!(
            blank_put["error"]["validation"]["external_auth_id"][0],
            "The external auth id cannot be blank."
        );

        // Updating via PUT preserves trailing spaces verbatim and rejects collisions.
        let collide_put = h
            .api(
                Method::PUT,
                &user_path,
                Some(json!({ "external_auth_id": "alice" })),
                422,
            )
            .await?;
        assert_eq!(
            collide_put["error"]["validation"]["external_auth_id"][0],
            "The external auth id has already been taken."
        );

        let patched = h
            .api(
                Method::PUT,
                &user_path,
                Some(json!({ "external_auth_id": "bob " })),
                200,
            )
            .await?;
        assert_eq!(patched["external_auth_id"], "bob ");

        // Omitting external_auth_id preserves "bob ", while explicit "" clears it.
        let preserved = h
            .api(
                Method::PUT,
                &user_path,
                Some(json!({ "name": "Alice Space Renamed" })),
                200,
            )
            .await?;
        assert_eq!(preserved["external_auth_id"], "bob ");

        let cleared = h
            .api(
                Method::PUT,
                &user_path,
                Some(json!({ "external_auth_id": "" })),
                200,
            )
            .await?;
        assert_eq!(cleared["external_auth_id"], "");
        Ok(())
    })
    .await
}
