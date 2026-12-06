//! HTTP contracts for search, transclusion and backlinks through the mounted router.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use common::{Result, live};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContainerInput,
    permissions::{EntityPermissionRule, PermissionsUpdater},
    references::ReferenceUpdater,
    repository::Repository,
    revisions::PageInput,
    search::SearchIndex,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::json;
use sqlx::AssertSqlSafe;
use std::{path::Path, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADMIN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MEMBER: &str = "cccccccccccccccccccccccccccccccccccccccc";
const BASE_URL: &str = "https://example.test/wiki";

fn config() -> Result<OxShelfConfig> {
    Ok(OxShelfConfig::from_pairs([
        ("APP_URL", BASE_URL),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
    ])?)
}

fn app(repo: Repository, sessions: FileSessions) -> Result<Router> {
    let config = config()?;
    let root = Path::new(ROOT);
    let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
    services.sessions = Box::new(sessions);
    Ok(web_router(WebApp::new(config, repo, services, root)?))
}

async fn session(fixture: &common::Fixture, files: &FileSessions, cookie: &str, id: u32) -> Result {
    if id == 1 {
        let users = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&fixture.pool)
            .await?;
    }
    let actor = fixture
        .repo
        .session_user(id)
        .await?
        .ok_or("missing session user")?;
    files.write(
        cookie,
        &serde_json::to_vec(&json!({
            "csrf":TOKEN, "user_id":id, "fingerprint":actor.session_fingerprint(TOKEN.as_bytes()),
            "flash":{}, "old":{}, "errors":{},
        }))?,
    )?;
    Ok(())
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    cookie: Option<&str>,
    csrf: bool,
) -> Result<Response<Body>> {
    let mut req = Request::builder().method(method).uri(format!("/wiki{path}"));
    if let Some(cookie) = cookie {
        req = req.header(header::COOKIE, format!("oxshelf_session={cookie}"));
    }
    if csrf {
        req = req.header("X-CSRF-TOKEN", TOKEN);
    }
    Ok(router.clone().oneshot(req.body(Body::empty())?).await?)
}

async fn html(router: &Router, path: &str, cookie: Option<&str>) -> Result<String> {
    let response = request(router, Method::GET, path, cookie, false).await?;
    let status = response.status();
    let result = String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await?.to_vec())?;
    assert_eq!(status, StatusCode::OK, "{path}");
    Ok(result)
}

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

fn page<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

#[tokio::test]
async fn search_ajax_advanced_form_and_page_view_obey_guest_visibility() -> Result {
    live(|f| async move {
        let config = config()?;
        let repo = f
            .repo
            .clone()
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&config));
        let admin = repo.user_context(1).await?;
        let settings = SettingsRepo::new(&repo);
        let book = repo.create_book(&admin, &container("Handbook")).await?.entity.key;
        let chapter = repo
            .create_chapter(&admin, book.id, &container("Details"))
            .await?
            .entity
            .key;
        let secret_book = repo
            .create_book(&admin, &container("Secret Book"))
            .await?
            .entity
            .key;
        let deny = EntityPermissionRule {
            role_id: 4,
            ..Default::default()
        };
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(&admin, secret_book, &[deny], None)
            .await?;
        let target = repo
            .create_page(
                &admin,
                book.id,
                Some(chapter.id),
                &PageInput {
                    template: Some(true),
                    ..page(
                        "Needle Template",
                        "<h2 id=\"heading\">Reusable Content</h2><p>&lt;script&gt;needle</p>",
                    )
                },
            )
            .await?
            .entity
            .key;
        let tags = f.table("tags");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (?,'page','Needle tag','v1',0)")))
            .bind(target.id).execute(&f.pool).await?;
        let hidden = repo
            .create_page(
                &admin,
                secret_book.id,
                None,
                &page("Needle hidden", "<p>Hidden Content</p>"),
            )
            .await?
            .entity
            .key;
        repo.create_draft_page_with_input(
            &admin,
            book.id,
            None,
            &page("Needle draft", "<p>draft content</p>"),
        )
        .await?;
        let root = repo
            .create_page(
                &admin,
                book.id,
                Some(chapter.id),
                &page(
                    "Overview",
                    &format!(
                        "<p>{{{{@{}#heading}}}} {{{{@{}}}}}</p><a href=\"/wiki/link/{}\">Backlink</a>",
                        target.id, hidden.id, target.id,
                    ),
                ),
            )
            .await?
            .entity
            .key;
        let views = f.table("views");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {views} (user_id,viewable_id,viewable_type,views) VALUES (1,?,'page',2)"
        )))
        .bind(target.id)
        .execute(&f.pool)
        .await?;
        let session_dir = tempfile::tempdir()?;
        let sessions = FileSessions::new(session_dir.path(), Duration::from_secs(3600));
        session(&f, &sessions, ADMIN, 1).await?;
        let router = app(f.repo.clone(), sessions)?;

        let redirect = request(&router, Method::GET, "/search?term=needle", None, false).await?;
        assert_eq!(redirect.status(), StatusCode::FOUND);
        assert_eq!(redirect.headers()[header::LOCATION], "/wiki/login");
        settings.set("app-public", &json!(true)).await?;

        for path in [
            "/search?term=needle".to_owned(),
            "/search?search=needle&types%5B%5D=page&exact%5B%5D=reusable&filters%5Bis_template%5D=true"
                .to_owned(),
            format!("/search/book/{}?term=needle", book.id),
            format!("/search/chapter/{}?term=needle", chapter.id),
            "/search/entity-selector?term=needle&types=page&permission=page-update".to_owned(),
            "/search/entity-selector?types=page".to_owned(),
            "/search/entity-selector-templates".to_owned(),
            "/search/entity-selector-templates?term=needle".to_owned(),
            "/search/suggest?term=needle".to_owned(),
        ] {
            let result = html(&router, &path, None).await?;
            assert!(result.contains("entity-list-item-name"), "{path}: {result}");
            assert!(
                result.contains(&format!("data-entity-id=\"{}\"", target.id)),
                "{path}: {result}"
            );
            assert!(
                result.contains("/wiki/books/handbook/page/needle-template"),
                "{path}: {result}"
            );
            assert!(!result.contains("Needle hidden"), "{path}");
            assert!(!result.contains("Needle draft"), "{path}");
            if path.contains("permission=") {
                assert!(result.contains("disabled"), "{result}");
            }
            if path == "/search?term=needle" {
                assert!(result.contains("<strong>Needle</strong>"), "{result}");
                assert!(result.contains("&lt;script&gt;"), "{result}");
                assert!(result.contains("tag-name highlight"), "{result}");
            }
        }
        let siblings = html(
            &router,
            &format!("/search/entity/siblings?entity_type=page&entity_id={}", root.id),
            None,
        )
        .await?;
        assert!(siblings.contains("Needle Template") && siblings.contains("Overview"));
        assert_eq!(
            request(
                &router,
                Method::GET,
                &format!("/search/book/{}?term=needle", secret_book.id),
                None,
                false
            )
            .await?
            .status(),
            StatusCode::NOT_FOUND
        );
        let search = html(&router, "/search/suggest?term=needle", Some(ADMIN)).await?;
        assert!(search.contains("Needle hidden") && !search.contains("Needle draft"));

        let sixth = "/search/suggest?term=absent1+absent2+absent3+absent4+absent5+needle";
        assert!(!html(&router, sixth, None).await?.contains("Needle Template"));
        assert!(html(&router, sixth, Some(ADMIN)).await?.contains("Needle Template"));

        let before = html(
            &router,
            "/search/suggest?term=overview+%7Bviewed_by_me%7D",
            Some(ADMIN),
        )
        .await?;
        assert!(!before.contains("Overview"));
        html(&router, "/books/handbook/page/overview", Some(ADMIN)).await?;
        let after = html(
            &router,
            "/search/suggest?term=overview+%7Bviewed_by_me%7D",
            Some(ADMIN),
        )
        .await?;
        assert!(after.contains("Overview"));
        let content = html(&router, "/books/handbook/page/overview", None).await?;
        assert!(content.contains("Reusable Content"));
        assert!(!content.contains("Hidden Content"));
        let references = html(&router, "/books/handbook/page/needle-template/references", None).await?;
        assert!(references.contains("/wiki/books/handbook/page/overview"));
        assert_eq!(
            request(
                &router,
                Method::GET,
                "/books/secret-book/page/needle-hidden/references",
                None,
                false
            )
            .await?
            .status(),
            StatusCode::NOT_FOUND
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn regeneration_checks_maintenance_permission_and_csrf() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let member = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Example Member",
                    email: "member@example.test",
                    password: Some("example password"),
                    role_ids: &[3],
                },
            )
            .await?;
        let book = repo
            .create_book(&admin, &container("Operations"))
            .await?
            .entity
            .key;
        let target = repo
            .create_page(&admin, book.id, None, &page("Target", ""))
            .await?
            .entity
            .key;
        repo.create_shelf(
            &admin,
            &ContainerInput {
                name: "Backlink shelf",
                description_html: &format!("<a href=\"{BASE_URL}/link/{}\">link</a>", target.id),
                ..Default::default()
            },
        )
        .await?;
        let dir = tempfile::tempdir()?;
        let sessions = FileSessions::new(dir.path(), Duration::from_secs(3600));
        session(&f, &sessions, ADMIN, 1).await?;
        session(&f, &sessions, MEMBER, member.id).await?;
        let router = app(repo.clone(), sessions)?;
        let route = "/settings/maintenance/regenerate-references";
        assert_eq!(
            request(&router, Method::POST, route, Some(ADMIN), false)
                .await?
                .status()
                .as_u16(),
            419
        );
        assert_eq!(
            request(&router, Method::POST, route, Some(MEMBER), true)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&router, Method::GET, route, Some(ADMIN), false)
                .await?
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        let table = f.table("references");
        let count = || {
            sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&f.pool)
        };
        assert_eq!(count().await?, 0);
        let response = request(&router, Method::POST, route, Some(ADMIN), true).await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/wiki/settings/maintenance#regenerate-references"
        );
        assert_eq!(count().await?, 1);
        let backlinks = html(&router, "/books/operations/page/target/references", Some(ADMIN)).await?;
        assert!(backlinks.contains("Backlink shelf"), "{backlinks}");
        for path in [
            "/settings/maintenance",
            "/shelves/backlink-shelf/references",
            "/books/operations/references",
        ] {
            html(&router, path, Some(ADMIN)).await?;
        }
        Ok(())
    })
    .await
}
