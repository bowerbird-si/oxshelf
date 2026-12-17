//! HTTP contracts for collaboration and book sorting on a mounted wiki.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    collaboration::{CommentRepo, Favourites, Tag, WatchLevel, Watches},
    config::OxShelfConfig,
    entities::ContainerInput,
    permissions::{EntityPermissionRule, PermissionsUpdater},
    revisions::PageInput,
    settings::SettingsRepo,
    sorting::SortRules,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{path::Path, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADMIN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const VIEWER: &str = "cccccccccccccccccccccccccccccccccccccccc";

struct Browser {
    router: Router,
    viewer: u32,
    _directory: tempfile::TempDir,
}

impl Browser {
    async fn new(f: &Fixture) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let sessions = FileSessions::new(directory.path(), Duration::from_secs(3600));
        let admin = f.repo.user_context(1).await?;
        let viewer = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "secret-picker@example.test",
                    password: Some("fixture-only-password"),
                    role_ids: &[3],
                },
            )
            .await?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only-password", 4)?)
            .execute(&f.pool)
            .await?;
        for (session, id) in [(ADMIN, 1), (VIEWER, viewer.id)] {
            let actor = f
                .repo
                .session_user(id)
                .await?
                .ok_or("missing authenticatable fixture")?;
            sessions.write(
                session,
                &serde_json::to_vec(&json!({
                    "csrf":TOKEN, "user_id":id, "fingerprint":actor.session_fingerprint(TOKEN.as_bytes()),
                    "flash":{}, "old":{}, "errors":{},
                }))?,
            )?;
        }
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://example.test/wiki"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
        ])?;
        let root = Path::new(ROOT);
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        services.sessions = Box::new(sessions);
        let router = web_router(WebApp::new(config, f.repo.clone(), services, root)?);
        Ok(Self {
            router,
            viewer: viewer.id,
            _directory: directory,
        })
    }

    async fn send(
        &self,
        user: &str,
        method: Method,
        path: &str,
        body: Option<(&str, String)>,
        csrf: bool,
    ) -> Result<(StatusCode, String)> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/wiki{path}"))
            .header(header::COOKIE, format!("oxshelf_session={user}"));
        if csrf {
            request = request.header("X-CSRF-TOKEN", TOKEN);
        }
        let payload = if let Some((kind, value)) = body {
            request = request.header(header::CONTENT_TYPE, kind);
            Body::from(value)
        } else {
            Body::empty()
        };
        let response = self.router.clone().oneshot(request.body(payload)?).await?;
        let status = response.status();
        let body = String::from_utf8(to_bytes(response.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        Ok((status, body))
    }

    async fn get(&self, user: &str, path: &str, expected: StatusCode) -> Result<String> {
        let (status, body) = self.send(user, Method::GET, path, None, true).await?;
        assert_eq!(
            status,
            expected,
            "GET {path}: {}",
            body.chars().take(350).collect::<String>()
        );
        Ok(body)
    }

    async fn json(
        &self,
        user: &str,
        method: Method,
        path: &str,
        value: Value,
        expected: StatusCode,
    ) -> Result<String> {
        let (status, body) = self
            .send(
                user,
                method,
                path,
                Some(("application/json", value.to_string())),
                true,
            )
            .await?;
        assert_eq!(
            status,
            expected,
            "{path}: {}",
            body.chars().take(350).collect::<String>()
        );
        Ok(body)
    }
}

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

#[tokio::test]
async fn mounted_templates_tags_and_user_pickers_hide_private_data() -> Result {
    live(|f| async move {
        let browser = Browser::new(&f).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let book = repo
            .create_book(&admin, &container("Collaboration"))
            .await?
            .entity;
        let regular = repo
            .create_page(
                &admin,
                book.key.id,
                None,
                &PageInput {
                    name: Some("Regular page"),
                    html: Some("<p>Regular private to this endpoint</p>"),
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key;
        let private = repo
            .create_page(
                &admin,
                book.key.id,
                None,
                &PageInput {
                    name: Some("Hidden fixture template"),
                    html: Some("<p>Template secret</p>"),
                    template: Some(true),
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key;
        PermissionsUpdater::new(repo)
            .update_entity_permissions(
                &admin,
                private,
                &[EntityPermissionRule {
                    role_id: 3,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        let mut first = 0;
        for i in (0..11).rev() {
            let name = format!("Fixture template {i:02}");
            let page = repo
                .create_page(
                    &admin,
                    book.key.id,
                    None,
                    &PageInput {
                        name: Some(&name),
                        html: Some("<p>Public template</p>"),
                        template: Some(true),
                        ..Default::default()
                    },
                )
                .await?;
            if i == 0 {
                first = page.entity.key.id;
            }
        }
        let fragment = browser
            .get(VIEWER, "/templates?search=fixture", StatusCode::OK)
            .await?;
        assert_eq!(fragment.matches("template-id=").count(), 10);
        assert!(fragment.find("Fixture template 00") < fragment.find("Fixture template 09"));
        assert!(!fragment.contains("Fixture template 10"));
        assert!(!fragment.contains("Hidden fixture template"));
        assert!(fragment.contains("search=fixture"));
        assert!(
            browser
                .get(VIEWER, "/templates?page=2&search=fixture", StatusCode::OK)
                .await?
                .contains("Fixture template 10")
        );
        let by_id = |id| format!("/templates/{id}");
        let json = browser.get(VIEWER, &by_id(first), StatusCode::OK).await?;
        assert_eq!(
            serde_json::from_str::<Value>(&json)?,
            serde_json::json!({"html":"<p>Public template</p>","markdown":""})
        );
        for (id, secret) in [(regular.id, "Regular private"), (private.id, "Template secret")] {
            assert!(
                !browser
                    .get(VIEWER, &by_id(id), StatusCode::NOT_FOUND)
                    .await?
                    .contains(secret)
            );
        }

        let form =
            "name=Collaboration&tags%5B0%5D%5Bname%5D=%20Docs%20&tags%5B0%5D%5Bvalue%5D=%20Reference%20";
        let (status, _) = browser
            .send(
                ADMIN,
                Method::PUT,
                "/books/collaboration",
                Some(("application/x-www-form-urlencoded", form.into())),
                true,
            )
            .await?;
        assert_eq!(status, StatusCode::FOUND);
        let names = browser
            .get(VIEWER, "/ajax/tags/suggest/names?search=Do", StatusCode::OK)
            .await?;
        assert_eq!(serde_json::from_str::<Value>(&names)?, json!(["Docs"]));
        let values = browser
            .get(VIEWER, "/ajax/tags/suggest/values?name=Docs", StatusCode::OK)
            .await?;
        assert_eq!(serde_json::from_str::<Value>(&values)?, json!(["Reference"]));
        assert!(
            browser
                .get(VIEWER, "/tags?name=Docs", StatusCode::OK)
                .await?
                .contains("Reference")
        );
        let tags = [Tag {
            name: "R&D + café*".into(),
            value: "A/B = C".into(),
        }];
        repo.update_page(
            &admin,
            regular.id,
            &PageInput {
                tags: Some(tags.to_vec()),
                ..Default::default()
            },
        )
        .await?;
        let tagged = browser
            .get(VIEWER, "/books/collaboration/page/regular-page", StatusCode::OK)
            .await?;
        let tagged_props =
            crate::inertia_test::parse_props(&tagged).ok_or("expected Inertia PageShow props")?;
        let tag_items = tagged_props["screen"]["tags"]
            .as_array()
            .ok_or("missing screen.tags")?;
        assert!(
            tag_items.iter().any(|t| {
                t["name_url"] == "/wiki/search?term=%5BR%26D+%2B+caf%C3%A9%2A%5D"
                    && t["url"] == "/wiki/search?term=%5BR%26D+%2B+caf%C3%A9%2A%3DA%2FB+%3D+C%5D"
            }),
            "missing encoded tag URLs in {tag_items:?}"
        );
        for kind in ["mention", "select"] {
            let path = format!("/search/users/{kind}?search=Placeholder");
            let html = browser.get(ADMIN, &path, StatusCode::OK).await?;
            assert!(html.contains("Jane Van Placeholder"));
            assert!(!html.contains("secret-picker@example.test"));
            browser.get(VIEWER, &path, StatusCode::FORBIDDEN).await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mounted_comments_return_the_expected_fragments_and_no_script() -> Result {
    live(|f| async move {
        let browser = Browser::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(&admin, &container("Discussions"))
            .await?
            .entity;
        let page = f
            .repo
            .create_page(
                &admin,
                book.key.id,
                None,
                &PageInput {
                    name: Some("Discussions"),
                    ..Default::default()
                },
            )
            .await?
            .entity;
        let path = format!("/comment/{}", page.key.id);
        let body =
            json!({"html":"<p>First comment</p><img src=x onerror=alert(1)>","content_ref":"bkmrk-p:1:"});
        let (code, _) = browser
            .send(
                ADMIN,
                Method::POST,
                &path,
                Some(("application/json", body.to_string())),
                false,
            )
            .await?;
        assert_eq!(code.as_u16(), 419);
        let root = browser
            .json(ADMIN, Method::POST, &path, body, StatusCode::OK)
            .await?;
        assert!(root.contains("class=\"comment-branch\""));
        assert!(root.contains("option:page-comment:comment-local-id=\"1\""));
        assert!(root.contains("First comment"));
        assert!(!root.contains("onerror"));
        let reply = browser
            .json(
                ADMIN,
                Method::POST,
                &path,
                json!({"html":"<p>Child comment</p>","parent_id":1}),
                StatusCode::OK,
            )
            .await?;
        assert!(reply.contains("option:page-comment:comment-local-id=\"2\""));
        browser
            .json(
                ADMIN,
                Method::PUT,
                "/comment/2/archive",
                json!({}),
                StatusCode::BAD_REQUEST,
            )
            .await?;
        let edited = browser
            .json(
                ADMIN,
                Method::PUT,
                "/comment/1",
                json!({"html":"<p>Edited root</p>"}),
                StatusCode::OK,
            )
            .await?;
        assert!(edited.contains("class=\"comment-box\""));
        assert!(!edited.contains("class=\"comment-branch\""));
        let comments = CommentRepo::new(&f.repo);
        for id in 3..=25 {
            comments
                .create(
                    &admin,
                    page.key.id,
                    &format!("<p>Reply depth {id}</p>"),
                    Some(id - 1),
                    "",
                )
                .await?;
        }
        let archived = browser
            .json(
                ADMIN,
                Method::PUT,
                "/comment/1/archive",
                json!({}),
                StatusCode::OK,
            )
            .await?;
        assert!(archived.contains("data-is-archived=\"true\""));
        assert!(archived.contains("Child comment"));
        assert_deep_replies(&archived)?;
        let full = browser
            .get(ADMIN, "/books/discussions/page/discussions", StatusCode::OK)
            .await?;
        // The legacy archive action still returns the complete nested
        // fragment. The Inertia page shell loads comments on demand via /ajax/ui.
        assert!(!full.contains("Edited root"));
        assert!(!full.contains("Reply depth 25"));
        let comments_json: Value = serde_json::from_str(
            &browser
                .get(
                    ADMIN,
                    &format!("/ajax/ui/pages/{}/comments", page.key.id),
                    StatusCode::OK,
                )
                .await?,
        )?;
        assert_eq!(comments_json["active"].as_array().map(Vec::len), Some(0));
        assert_eq!(comments_json["archived"].as_array().map(Vec::len), Some(1));
        let restored = browser
            .json(
                ADMIN,
                Method::PUT,
                "/comment/1/unarchive",
                json!({}),
                StatusCode::OK,
            )
            .await?;
        assert!(restored.contains("data-is-archived=\"false\""));
        let deleted = browser
            .json(ADMIN, Method::DELETE, "/comment/1", json!({}), StatusCode::OK)
            .await?;
        assert_eq!(
            serde_json::from_str::<Value>(&deleted)?,
            json!({"message":"Comment deleted"})
        );
        Ok(())
    })
    .await
}

fn assert_deep_replies(html: &str) -> Result {
    let mut tail = html;
    for id in 1..25 {
        let start = format!("option:page-comment:comment-local-id=\"{id}\"");
        tail = tail.split_once(&start).ok_or("missing comment")?.1;
        let children = tail
            .split_once("class=\"comment-branch-children flex\"")
            .ok_or("missing children container")?
            .1;
        let before_next = children
            .split_once("class=\"comment-branch\"")
            .ok_or("missing reply branch")?
            .0;
        assert!(
            !before_next.contains("</div>"),
            "reply after {id} is not nested inside its parent"
        );
    }
    assert!(tail.contains("option:page-comment:comment-local-id=\"25\""));
    assert!(tail.contains("Reply depth 25"));
    Ok(())
}

#[tokio::test]
async fn mounted_sort_rules_personal_actions_and_preference_validation() -> Result {
    live(|f| async move {
        let browser = Browser::new(&f).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin,&container("Sortable")).await?.entity;
        let page = repo.create_page(&admin,book.key.id,None,&PageInput {name:Some("Item"),..Default::default()}).await?.entity;
        let settings = "/settings/sorting";
        let rules_path = "/settings/sorting/rules";
        browser.get(VIEWER,settings,StatusCode::FORBIDDEN).await?;
        browser.get(ADMIN,settings,StatusCode::OK).await?;
        let new = browser.get(ADMIN,"/settings/sorting/rules/new",StatusCode::OK).await?;
        assert!(new.contains("name_numeric_desc"));
        let rule = json!({"name":"Example order","sequence":"name_desc,chapters_first"});
        let (code,_) = browser.send(ADMIN,Method::POST,rules_path,Some(("application/json",rule.to_string())),false).await?;
        assert_eq!(code.as_u16(),419);
        browser.json(ADMIN,Method::POST,rules_path,rule,StatusCode::FOUND).await?;
        let id = SortRules::new(repo).list().await?[0].id;
        let edit = format!("{rules_path}/{id}");
        assert!(browser.get(ADMIN,&edit,StatusCode::OK).await?.contains("name_desc,chapters_first"));
        browser.json(ADMIN,Method::PUT,&edit,json!({"name":"Updated order","sequence":"updated_date_desc"}),StatusCode::FOUND).await?;
        browser.get(VIEWER,"/books/sortable/sort",StatusCode::FORBIDDEN).await?;
        let sort = browser.get(ADMIN,"/books/sortable/sort",StatusCode::OK).await?;
        assert!(sort.contains("Updated order"));
        assert!(browser.get(VIEWER,"/books/sortable/sort-item",StatusCode::OK).await?.contains("class=\"sort-box\""));
        let target = json!({"type":"page","id":page.key.id,"id_unused":99,"sort":9,"book":book.key.id,"parentChapter":null});
        browser.json(ADMIN,Method::PUT,"/books/sortable/sort",json!({"sort-tree":[target]}),StatusCode::FOUND).await?;
        assert_eq!(repo.entity(page.key).await?.ok_or("missing page")?.priority,Some(9));
        browser.json(ADMIN,Method::PUT,"/books/sortable/sort",json!({"auto-sort":id}),StatusCode::FOUND).await?;
        assert_eq!(repo.entity(page.key).await?.ok_or("missing page")?.priority,Some(1));
        browser.json(ADMIN,Method::DELETE,&edit,json!({"confirm":"true"}),StatusCode::FOUND).await?;
        browser.get(ADMIN,&edit,StatusCode::NOT_FOUND).await?;

        let target = json!({"type":"book","id":book.key.id});
        browser.json(VIEWER,Method::POST,"/favourites/add",target.clone(),StatusCode::FOUND).await?;
        let fav_added = crate::inertia_test::parse_props(&browser.get(VIEWER,"/favourites",StatusCode::OK).await?)
            .ok_or("expected Inertia Favourites/Index props")?;
        assert!(fav_added["entities"].to_string().contains("Sortable"));
        browser.json(VIEWER,Method::POST,"/favourites/remove",target,StatusCode::FOUND).await?;
        let fav_removed = crate::inertia_test::parse_props(&browser.get(VIEWER,"/favourites",StatusCode::OK).await?)
            .ok_or("expected Inertia Favourites/Index props")?;
        assert!(!fav_removed["entities"].to_string().contains("Sortable"));
        browser.json(VIEWER,Method::PUT,"/watching/update",json!({"type":"book","id":book.key.id,"level":"updates"}),StatusCode::FORBIDDEN).await?;
        browser.json(ADMIN,Method::PUT,"/watching/update",json!({"type":"book","id":book.key.id,"level":"evil"}),StatusCode::UNPROCESSABLE_ENTITY).await?;
        browser.json(ADMIN,Method::PUT,"/watching/update",json!({"type":"book","id":book.key.id,"level":"comments"}),StatusCode::FOUND).await?;
        let prefs = SettingsRepo::new(repo);
        browser.json(VIEWER,Method::PATCH,"/preferences/change-view/books",json!({"view":"grid"}),StatusCode::FOUND).await?;
        browser.json(VIEWER,Method::PATCH,"/preferences/change-view/admin",json!({"view":"grid"}),StatusCode::UNPROCESSABLE_ENTITY).await?;
        assert_eq!(prefs.get_user(browser.viewer,"books_view_type").await?,"grid");
        browser.json(VIEWER,Method::PATCH,"/preferences/change-sort/books",json!({"sort":"name","order":"desc"}),StatusCode::FOUND).await?;
        assert_eq!(prefs.get_user(browser.viewer,"books_sort_order").await?,"desc");
        browser.json(VIEWER,Method::PATCH,"/preferences/change-expansion/home-details",json!({"expand":"arbitrary"}),StatusCode::UNPROCESSABLE_ENTITY).await?;
        browser.json(VIEWER,Method::PATCH,"/preferences/change-expansion/home-details",json!({"expand":true}),StatusCode::NO_CONTENT).await?;
        browser.json(VIEWER,Method::PATCH,"/preferences/update-code-language-favourite",json!({"language":"rust","active":true}),StatusCode::NO_CONTENT).await?;
        browser.json(VIEWER,Method::PATCH,"/preferences/update-code-language-favourite",json!({"language":"rust","active":"true"}),StatusCode::UNPROCESSABLE_ENTITY).await?;
        assert_eq!(prefs.get_user(browser.viewer,"code-language-favourites").await?,"rust");
        Ok(())
    }).await
}

#[tokio::test]
async fn duplicate_page_and_chapter_sort_entries_reject_the_whole_map() -> Result {
    live(|f| async move {
        let browser = Browser::new(&f).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let source = repo.create_book(&admin, &container("Source")).await?.entity;
        let target = repo.create_book(&admin, &container("Target")).await?.entity;
        let chapter = repo.create_chapter(&admin, source.key.id, &container("Chapter")).await?.entity;
        let page = repo.create_page(&admin, source.key.id, None, &PageInput {
            name: Some("Page"), ..Default::default()
        }).await?.entity;
        let item = |row: &oxshelf_core::models::Entity, book, sort| {
            json!({"type":row.key.kind.as_str(),"id":row.key.id,"book":book,"sort":sort})
        };
        for (duplicated, other) in [(&page, &chapter), (&chapter, &page)] {
            let map = json!({"sort-tree":[
                item(other,target.key.id,3),
                item(duplicated,target.key.id,4),
                item(duplicated,source.key.id,5),
            ]});
            browser.json(ADMIN, Method::PUT, "/books/source/sort", map, StatusCode::UNPROCESSABLE_ENTITY).await?;
            let malformed_dup = json!({"sort-tree":[
                item(duplicated,target.key.id,4),
                {"type":duplicated.key.kind.as_str(),"id":duplicated.key.id,"book":source.key.id},
            ]});
            browser.json(ADMIN, Method::PUT, "/books/source/sort", malformed_dup, StatusCode::UNPROCESSABLE_ENTITY).await?;
            for row in [&page, &chapter] {
                assert_eq!(repo.entity(row.key).await?.as_ref(), Some(row));
            }
        }
        let history = f.table("slug_history");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {history}")))
            .fetch_one(&f.pool).await?;
        assert_eq!(count, 0);
        Ok(())
    }).await
}

#[tokio::test]
async fn personal_actions_require_a_visible_book_and_do_not_mutate_on_not_found() -> Result {
    live(|f| async move {
        let browser = Browser::new(&f).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let grants = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {grants} (permission_id,role_id) VALUES (78,3)"
        )))
        .execute(&f.pool)
        .await?;
        let viewer = repo.user_context(browser.viewer).await?;
        let book = repo
            .create_book(&admin, &container("Unlisted Parent"))
            .await?
            .entity;
        let mut pages = Vec::new();
        for name in ["Saved Child", "Unsaved Child"] {
            pages.push(
                repo.create_page(
                    &admin,
                    book.key.id,
                    None,
                    &PageInput {
                        name: Some(name),
                        ..Default::default()
                    },
                )
                .await?
                .entity
                .key,
            );
        }
        let favourites = Favourites::new(repo);
        favourites.set(&viewer, pages[0], true).await?;
        let permissions = PermissionsUpdater::new(repo);
        permissions
            .update_entity_permissions(
                &admin,
                book.key,
                &[EntityPermissionRule {
                    role_id: 3,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        for &key in &pages {
            permissions
                .update_entity_permissions(
                    &admin,
                    key,
                    &[EntityPermissionRule {
                        role_id: 3,
                        view: true,
                        ..Default::default()
                    }],
                    None,
                )
                .await?;
            assert!(repo.visible_entity(&viewer, key).await?.is_some());
        }
        assert!(repo.visible_book(&viewer, book.key.id).await?.is_none());
        let index = browser.get(VIEWER, "/favourites", StatusCode::OK).await?;
        assert!(!index.contains("Saved Child"));
        assert!(!index.contains("unlisted-parent"));
        for (method, path, key) in [
            (Method::POST, "/favourites/add", pages[1]),
            (Method::POST, "/favourites/remove", pages[0]),
            (Method::PUT, "/watching/update", pages[1]),
        ] {
            browser
                .json(
                    VIEWER,
                    method,
                    path,
                    json!({"type":"page","id":key.id,"level":"updates"}),
                    StatusCode::NOT_FOUND,
                )
                .await?;
        }
        assert!(favourites.contains(&viewer, pages[0]).await?);
        assert!(!favourites.contains(&viewer, pages[1]).await?);
        assert_eq!(
            Watches::new(repo).level(&viewer, pages[1]).await?,
            WatchLevel::Default
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tag_and_book_lists_apply_validated_personal_sort_defaults() -> Result {
    live(|f| async move {
        let browser = Browser::new(&f).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        for (book, tags) in [
            ("Alpha Book", vec![("Alpha Label", "a"), ("Zulu Label", "z")]),
            ("Zulu Book", vec![("Zulu Label", "z")]),
        ] {
            let tags: Vec<_> = tags
                .into_iter()
                .map(|(name, value)| Tag {
                    name: name.into(),
                    value: value.into(),
                })
                .collect();
            repo.create_book(
                &admin,
                &ContainerInput {
                    tags: Some(tags),
                    ..container(book)
                },
            )
            .await?;
        }
        for (kind, path, field, invalid, first, last) in [
            (
                "tags",
                "/tags",
                "usages",
                "created_at",
                "Alpha Label",
                "Zulu Label",
            ),
            ("books", "/books", "name", "usages", "Alpha Book", "Zulu Book"),
        ] {
            let assert_order = |html: &str, a: &str, b: &str| -> Result {
                let props =
                    crate::inertia_test::parse_props(html).ok_or("expected Inertia props for list")?;
                let list = if kind == "tags" {
                    props["tags"].to_string()
                } else {
                    props["screen"]["books"].to_string()
                };
                assert!(
                    list.find(a).ok_or("first item missing")? < list.find(b).ok_or("second item missing")?,
                    "{kind}: expected {a} before {b} in {list}"
                );
                Ok(())
            };
            let pref = format!("/preferences/change-sort/{kind}");
            assert_order(&browser.get(VIEWER, path, StatusCode::OK).await?, first, last)?;
            for input in [
                json!({"sort":invalid,"order":"asc"}),
                json!({"sort":field,"order":"sideways"}),
            ] {
                browser
                    .json(
                        VIEWER,
                        Method::PATCH,
                        &pref,
                        input,
                        StatusCode::UNPROCESSABLE_ENTITY,
                    )
                    .await?;
            }
            browser
                .json(
                    VIEWER,
                    Method::PATCH,
                    &pref,
                    json!({"sort":field,"order":"desc"}),
                    StatusCode::FOUND,
                )
                .await?;
            assert_order(&browser.get(VIEWER, path, StatusCode::OK).await?, last, first)?;
            assert_order(&browser.get(ADMIN, path, StatusCode::OK).await?, first, last)?;
            let query = format!("{path}?sort={field}&order=asc");
            assert_order(&browser.get(VIEWER, &query, StatusCode::OK).await?, first, last)?;
        }
        Ok(())
    })
    .await
}
