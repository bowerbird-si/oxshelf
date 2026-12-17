//! HTTP contracts for search, transclusion and backlinks through the mounted router.

use crate::common::{self, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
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
            assert!(!result.contains("Needle hidden"), "{path}");
            assert!(!result.contains("Needle draft"), "{path}");
            if path.starts_with("/search?") {
                let page = crate::inertia_test::parse_page(&result).ok_or("expected Inertia Search/Index")?;
                assert_eq!(page["component"], "Search/Index", "{path}");
                let entities = page["props"]["entities"].as_array().ok_or("missing entities prop")?;
                let hit = entities
                    .iter()
                    .find(|e| e["id"].as_u64() == Some(target.id))
                    .ok_or("missing target hit in search entities")?;
                assert_eq!(hit["url"], "/books/handbook/page/needle-template");
                if path == "/search?term=needle" {
                    assert!(
                        hit["matched_name"]
                            .as_str()
                            .is_some_and(|s| s.contains("<strong>Needle</strong>")),
                        "{hit}"
                    );
                    assert!(
                        hit["matched_excerpt"]
                            .as_str()
                            .is_some_and(|s| s.contains("&lt;script&gt;")),
                        "{hit}"
                    );
                    assert!(
                        hit["tags"]
                            .as_array()
                            .is_some_and(|tags| tags.iter().any(|t| t["name"] == "Needle tag")),
                        "{hit}"
                    );
                }
            } else {
                assert!(result.contains("entity-list-item-name"), "{path}: {result}");
                assert!(
                    result.contains(&format!("data-entity-id=\"{}\"", target.id)),
                    "{path}: {result}"
                );
                assert!(
                    result.contains("/wiki/books/handbook/page/needle-template"),
                    "{path}: {result}"
                );
                if path.contains("permission=") {
                    assert!(result.contains("disabled"), "{result}");
                }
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
        let ref_props =
            crate::inertia_test::parse_props(&references).ok_or("expected Inertia EntityReferences props")?;
        assert!(
            ref_props["references"]
                .as_array()
                .is_some_and(|list| list.iter().any(|r| {
                    r["from"]["url"] == "/books/handbook/page/overview"
                        || r["from"]["url"] == "/wiki/books/handbook/page/overview"
                })),
            "{ref_props}"
        );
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

#[tokio::test]
async fn sibling_navigation_uses_session_shelf_and_has_no_thousand_row_cap() -> Result {
    live(|f| async move {
        let repo = f.repo.clone();
        let admin = repo.user_context(1).await?;
        SettingsRepo::new(&repo).set("app-public", &json!(true)).await?;
        let alpha = repo
            .create_book(&admin, &container("Alpha member"))
            .await?
            .entity
            .key;
        let zulu = repo
            .create_book(&admin, &container("Zulu member"))
            .await?
            .entity
            .key;
        let outside = repo
            .create_book(&admin, &container("Outside book"))
            .await?
            .entity
            .key;
        let hidden = repo
            .create_book(&admin, &container("Hidden member"))
            .await?
            .entity
            .key;
        let shelf = repo
            .create_shelf_with_books(
                &admin,
                &container("Reading list"),
                &[zulu.id, hidden.id, alpha.id],
            )
            .await?
            .entity
            .key;
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(
                &admin,
                hidden,
                &[EntityPermissionRule {
                    role_id: 4,
                    ..Default::default()
                }],
                None,
            )
            .await?;

        let dir = tempfile::tempdir()?;
        let sessions = FileSessions::new(dir.path(), Duration::from_secs(3600));
        let router = app(repo.clone(), sessions)?;
        let visit = request(&router, Method::GET, "/shelves/reading-list", None, false).await?;
        assert_eq!(visit.status(), StatusCode::OK);
        let cookie = visit.headers()[header::SET_COOKIE]
            .to_str()?
            .split(';')
            .next()
            .and_then(|pair| pair.strip_prefix("oxshelf_session="))
            .ok_or("missing session cookie")?;
        let path = format!("/search/entity/siblings?entity_type=book&entity_id={}", alpha.id);
        let context = html(&router, &path, Some(cookie)).await?;
        assert!(
            context.find("Zulu member").ok_or("missing shelf member")?
                < context.find("Alpha member").ok_or("missing shelf member")?
        );
        assert!(!context.contains("Outside book") && !context.contains("Hidden member"));
        let explicit = html(&router, &format!("{path}&shelf={}", shelf.id), None).await?;
        assert!(explicit.contains("Zulu member") && !explicit.contains("Outside book"));
        let outside_path = format!(
            "/search/entity/siblings?entity_type=book&entity_id={}",
            outside.id
        );
        assert!(
            html(&router, &outside_path, Some(cookie))
                .await?
                .contains("Outside book")
        );

        // Import a large number of direct page siblings through the same schema.
        // Draft and hidden checks still apply to this metadata-only endpoint.
        let root = repo
            .create_page(&admin, alpha.id, None, &page("Root", "<p>Unique body marker</p>"))
            .await?
            .entity
            .key;
        let draft = repo
            .create_draft_page_with_input(&admin, alpha.id, None, &page("Unpublished sibling", ""))
            .await?
            .entity
            .key;
        let entities = f.table("entities");
        let bodies = f.table("entity_page_data");
        let mut rows = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
            "INSERT INTO {entities} (id,type,name,slug,book_id,priority) "
        ));
        let imported = 20_000..21_002u64;
        rows.push_values(imported.clone(), |mut row, id| {
            row.push_bind(id)
                .push_bind("page")
                .push_bind(format!("Imported sibling {id}"))
                .push_bind(format!("imported-{id}"))
                .push_bind(alpha.id)
                .push_bind(id);
        });
        rows.build().execute(&f.pool).await?;
        let mut rows = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
            "INSERT INTO {bodies} (page_id,draft,template,revision_count,editor,html,text,markdown) "
        ));
        rows.push_values(imported, |mut row, id| {
            row.push_bind(id).push_unseparated(",0,0,0,'wysiwyg','','',''");
        });
        rows.build().execute(&f.pool).await?;
        let joint = f.table("joint_permissions");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {joint} (role_id,entity_type,entity_id,status,owner_id)
             SELECT j.role_id,j.entity_type,e.id,j.status,j.owner_id FROM {joint} j
             CROSS JOIN {entities} e WHERE j.entity_id=? AND j.entity_type='page'
             AND e.type='page' AND e.id BETWEEN 20000 AND 21001"
        )))
        .bind(root.id)
        .execute(&f.pool)
        .await?;
        let full = html(
            &router,
            &format!("/search/entity/siblings?entity_type=page&entity_id={}", root.id),
            None,
        )
        .await?;
        assert!(full.contains("Imported sibling 21001"));
        assert!(!full.contains("Unpublished sibling") && !full.contains("Unique body marker"));
        let draft = request(
            &router,
            Method::GET,
            &format!("/search/entity/siblings?entity_type=page&entity_id={}", draft.id),
            None,
            false,
        )
        .await?;
        assert_eq!(draft.status(), StatusCode::NOT_FOUND);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn entity_details_display_only_visible_backlinks_and_ajax_uses_ordinary_excerpt() -> Result {
    live(|f| async move {
        let cfg = config()?;
        let repo = f
            .repo
            .clone()
            .with_domain_hook(ReferenceUpdater::from_config(&cfg))
            .with_domain_hook(SearchIndex);
        let admin = repo.user_context(1).await?;
        SettingsRepo::new(&repo).set("app-public", &json!(true)).await?;
        let shelf = repo
            .create_shelf(&admin, &container("Count shelf"))
            .await?
            .entity
            .key;
        let book = repo
            .create_book(&admin, &container("Count book"))
            .await?
            .entity
            .key;
        let chapter = repo
            .create_chapter(&admin, book.id, &container("Count chapter"))
            .await?
            .entity
            .key;
        let target = repo
            .create_page(&admin, book.id, Some(chapter.id), &page("Count page", ""))
            .await?
            .entity
            .key;
        let bodies = format!("<p>Intro {} separatedsearch</p>", "é".repeat(220));
        repo.create_page(&admin, book.id, Some(chapter.id), &page("Excerpt", &bodies))
            .await?;
        let links = [
            (shelf, "/shelves/count-shelf"),
            (book, "/books/count-book"),
            (chapter, "/books/count-book/chapter/count-chapter"),
            (target, "/books/count-book/page/count-page"),
        ];
        let anchors = links
            .iter()
            .map(|(_, url)| format!("<a href='/wiki{url}'>Link</a>"))
            .collect::<String>();
        let hidden = repo
            .create_page(&admin, book.id, None, &page("Hidden source", &anchors))
            .await?
            .entity
            .key;
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(
                &admin,
                hidden,
                &[EntityPermissionRule {
                    role_id: 4,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        let dir = tempfile::tempdir()?;
        let sessions = FileSessions::new(dir.path(), Duration::from_secs(3600));
        session(&f, &sessions, ADMIN, 1).await?;
        let router = app(f.repo.clone(), sessions)?;
        for (_, url) in links {
            let expected_ref = format!("/wiki{url}/references");
            let guest_props = crate::inertia_test::parse_props(&html(&router, url, None).await?)
                .ok_or("expected Inertia props for guest")?;
            assert_eq!(guest_props["screen"]["reference_count"], 0, "{url}");
            let admin_props = crate::inertia_test::parse_props(&html(&router, url, Some(ADMIN)).await?)
                .ok_or("expected Inertia props for admin")?;
            assert_eq!(admin_props["screen"]["reference_count"], 1, "{url}");
            assert_eq!(admin_props["screen"]["references_url"], expected_ref, "{url}");
        }
        let source = repo
            .create_page(&admin, book.id, None, &page("Public source", &anchors))
            .await?
            .entity
            .key;
        for (key, url) in links {
            let expected_ref = format!("/wiki{url}/references");
            let shown = html(&router, url, None).await?;
            let shown_props =
                crate::inertia_test::parse_props(&shown).ok_or("expected Inertia props for public source")?;
            assert_eq!(shown_props["screen"]["reference_count"], 1, "{url}");
            assert_eq!(shown_props["screen"]["references_url"], expected_ref, "{url}");
            let rows = oxshelf_core::references::ReferenceStore::new(&repo)
                .incoming(&repo.public_user().await?, key)
                .await?;
            assert_eq!(
                rows.into_iter().map(|(row, _)| row.key).collect::<Vec<_>>(),
                [source]
            );
        }

        for path in [
            format!("/search/book/{}?term=separatedsearch", book.id),
            format!("/search/chapter/{}?term=separatedsearch", chapter.id),
            "/search/entity-selector?term=separatedsearch&types=page".to_owned(),
        ] {
            let result = html(&router, &path, None).await?;
            let preview = format!("Intro {}...", "é".repeat(91));
            assert!(result.contains(&preview), "{path}: {result}");
            assert!(!result.contains("<strong>separatedsearch</strong>"));
        }
        // A metadata-only query must work even when its connection cannot
        // access the usual body columns. Rename only this fixture's columns.
        let pages = f.table("entity_page_data");
        let containers = f.table("entity_container_data");
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {pages} RENAME COLUMN text TO unavailable_text, RENAME COLUMN html TO unavailable_html"
        ))).execute(&f.pool).await?;
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {containers} RENAME COLUMN description TO unavailable_description, RENAME COLUMN description_html TO unavailable_html"
        ))).execute(&f.pool).await?;
        let siblings = html(&router, &format!("/search/entity/siblings?entity_type=page&entity_id={}", target.id), None).await?;
        assert!(siblings.contains("Count page") && siblings.contains("Excerpt"));
        let suggestion = html(&router, "/search/suggest?term=separatedsearch", None).await?;
        assert!(suggestion.contains("Excerpt") && !suggestion.contains("Intro"));
        Ok(())
    })
    .await
}
