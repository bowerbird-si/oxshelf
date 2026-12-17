//! Wave 2 HTTP and strict-CSP browser contract, under a mounted application URL.

use crate::common::{self, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use dom_query::Document;
use oxshelf::{Services, WebApp};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    auth::UserContext,
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql},
    entities::{ContainerInput, FieldUpdate},
    knowledge_graph::{MAX_SUBPAGE_DEPTH, WorkflowStatus},
    models::{Entity, EntityKey},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::ReferenceUpdater,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    settings::SettingsRepo,
    trash::TrashCan,
    users::UserInput,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "dddddddddddddddddddddddddddddddddddddddd";
const XSS_TEXT: &str = "<img src=x onerror=window.__xss=1>";
const XSS_ESCAPED: &str = "&lt;img src=x onerror=window.__xss=1&gt;";

struct Wiki {
    router: Router,
    repo: Repository,
    admin: UserContext,
    cookie_name: String,
    sessions: FileSessions,
    _tmp: tempfile::TempDir,
}

async fn seed_admin(pool: &DbPool, table: &str) -> Result {
    pool.acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET password=? WHERE id=1"
            )))
            .bind(bcrypt::hash("fixture-only password", 4)?.as_str()),
        )
        .await?;
    Ok(())
}

impl Wiki {
    async fn mysql(f: &common::Fixture, url: &str) -> Result<Self> {
        f.install_oxshelf().await?;
        seed_admin(&f.pool.clone().into(), &f.table("users")).await?;
        Self::new(f.repo.clone(), url).await
    }

    async fn new(repo: Repository, url: &str) -> Result<Self> {
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", url),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let root = Path::new(ROOT);
        let tmp = tempfile::tempdir()?;
        let sessions = FileSessions::new(tmp.path(), Duration::from_secs(3600));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        services.sessions = Box::new(FileSessions::new(tmp.path(), Duration::from_secs(3600)));
        let repo = repo
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&config));
        let admin = repo.user_context(1).await?;
        let cookie_name = config.session_cookie_name().to_owned();
        let app = Arc::new(WebApp::new(config, repo.clone(), services, root)?);
        let wiki = Self {
            router: app.manual_queue_router(),
            repo,
            admin,
            cookie_name,
            sessions,
            _tmp: tmp,
        };
        wiki.sign_in(1).await?;
        Ok(wiki)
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
                "csrf":CSRF, "user_id":user, "fingerprint":actor.session_fingerprint(CSRF.as_bytes()),
                "flash":{}, "old":{}, "errors":{}
            }))?,
        )?;
        Ok(())
    }

    async fn reader(&self) -> Result<(u32, u32)> {
        let role = self
            .repo
            .create_role(
                &self.admin,
                &RoleInput {
                    name: "Graph Reader",
                    permissions: &[
                        Permission::BookshelfViewAll,
                        Permission::BookViewAll,
                        Permission::ChapterViewAll,
                        Permission::PageViewAll,
                        Permission::PageCreateAll,
                        Permission::AccessApi,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let user = self
            .repo
            .create_user(
                &self.admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-graph@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        Ok((user.id, role.id))
    }

    async fn acl(&self, key: EntityKey, role_id: u32, view: bool) -> Result {
        PermissionsUpdater::new(&self.repo)
            .update_entity_permissions(
                &self.admin,
                key,
                &[EntityPermissionRule {
                    role_id,
                    view,
                    create: false,
                    update: false,
                    delete: false,
                }],
                None,
            )
            .await?;
        Ok(())
    }

    async fn book(&self, name: &str) -> Result<Entity> {
        Ok(self
            .repo
            .create_book(
                &self.admin,
                &ContainerInput {
                    name,
                    description_html: "<p>Graph handbook</p>",
                    ..Default::default()
                },
            )
            .await?
            .entity)
    }

    async fn page(&self, book: &Entity, name: &str, html: &str) -> Result<Entity> {
        Ok(self
            .repo
            .create_page(
                &self.admin,
                book.key.id,
                None,
                &PageInput {
                    name: Some(name),
                    html: Some(html),
                    ..Default::default()
                },
            )
            .await?
            .entity)
    }

    async fn parent(&self, child: &Entity, parent: &Entity) -> Result {
        Ok(self
            .repo
            .set_page_parent(&self.admin, child.key.id, Some(parent.key.id))
            .await?)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: String,
    ) -> Result<Response<Body>> {
        let mut req = Request::builder().method(method).uri(format!("/wiki{path}"));
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        {
            req = req.header(header::COOKIE, format!("{}={SESSION}", self.cookie_name));
        }
        for &(name, value) in headers {
            req = req.header(name, value);
        }
        Ok(self.router.clone().oneshot(req.body(Body::from(body))?).await?)
    }

    async fn get(&self, path: &str) -> Result<Response<Body>> {
        self.request(Method::GET, path, &[], String::new()).await
    }

    async fn post(&self, path: &str, body: &str) -> Result<Response<Body>> {
        self.request(
            Method::POST,
            path,
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("x-csrf-token", CSRF),
            ],
            body.into(),
        )
        .await
    }

    async fn html(&self, path: &str) -> Result<String> {
        let response = self.get(path).await?;
        let status = response.status();
        let body = body(response).await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "GET {path}: {}",
            &body[..body.floor_char_boundary(body.len().min(500))]
        );
        Ok(body)
    }

    async fn ui_post_json(&self, path: &str, payload: Value) -> Result<(StatusCode, Value)> {
        let response = self
            .request(
                Method::POST,
                path,
                &[
                    ("content-type", "application/json"),
                    ("accept", "application/json"),
                    ("x-csrf-token", CSRF),
                ],
                payload.to_string(),
            )
            .await?;
        let status = response.status();
        let content = body(response).await?;
        let value = serde_json::from_str(&content).unwrap_or(Value::Null);
        Ok((status, value))
    }
}

async fn body(response: Response<Body>) -> Result<String> {
    Ok(String::from_utf8(
        to_bytes(response.into_body(), 4 * 1024 * 1024).await?.to_vec(),
    )?)
}

fn path(book: &Entity, page: &Entity) -> String {
    format!("/books/{}/page/{}", book.slug, page.slug)
}

fn page_prose(html: &str) -> Result<String> {
    let props = crate::inertia_test::parse_props(html).ok_or("expected Inertia PageShow props")?;
    Ok(props["screen"]["html"]
        .as_str()
        .ok_or("missing screen.html")?
        .to_owned())
}

async fn json_body(response: Response<Body>) -> Result<Value> {
    let code = response.status();
    let data = body(response).await?;
    assert_eq!(code, StatusCode::OK, "{data}");
    Ok(serde_json::from_str(&data)?)
}

async fn previews(wiki: &Wiki, f: &common::Fixture) -> Result {
    let book = wiki.book("Field Notes").await?;
    let parent = wiki.page(&book, "Private Parent", "<p>Parent</p>").await?;
    let page = wiki
        .page(&book, "A Safe Preview", &format!("<p>{XSS_ESCAPED}</p>"))
        .await?;
    wiki.parent(&page, &parent).await?;
    // Keep this validator stable between requests even at a clock tick.
    let pool: DbPool = f.pool.clone().into();
    pool.acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {} SET updated_at='2001-02-03 04:05:06' WHERE type='page' AND id=?",
                f.table("entities")
            )))
            .bind(i64::try_from(page.key.id)?),
        )
        .await?;
    let (reader, role) = wiki.reader().await?;
    pool.acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {} SET updated_at='2001-02-03 04:05:06' WHERE page_id=?",
                f.table("oxshelf_page_extensions")
            )))
            .bind(i64::try_from(page.key.id)?),
        )
        .await?;
    wiki.sign_in(reader).await?;
    let url = format!("/ajax/hover-preview/page/{}", page.key.id);
    let response = wiki.get(&url).await?;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "private, no-cache");
    assert_eq!(response.headers()[header::VARY], "Cookie");
    let etag = response.headers()[header::ETAG].to_str()?.to_owned();
    let data = json_body(response).await?;
    assert_eq!(data["excerpt"], XSS_TEXT);
    let timestamp = data["updated_at"].as_str().ok_or("missing updated_at")?;
    time::OffsetDateTime::parse(timestamp, &time::format_description::well_known::Rfc3339)?;
    assert_eq!(
        data["breadcrumbs"],
        json!([{"label":"Field Notes"},{"label":"Private Parent"}])
    );
    let conditional = |tag: String| {
        let url = url.clone();
        async move {
            wiki.request(Method::GET, &url, &[("if-none-match", &tag)], String::new())
                .await
        }
    };
    let cached = conditional(format!("W/{etag}")).await?;
    assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    assert!(body(cached).await?.is_empty());
    SettingsRepo::new(&wiki.repo)
        .set_user(reader, "language", "fr")
        .await?;
    let localized = conditional(etag.clone()).await?;
    assert_eq!(localized.status(), StatusCode::OK);
    let etag = localized.headers()[header::ETAG].to_str()?.to_owned();
    assert_eq!(json_body(localized).await?["updated_at"], data["updated_at"]);
    wiki.repo
        .update_page(
            &wiki.admin,
            page.key.id,
            &PageInput {
                html: Some("<p>Changed content</p>"),
                ..Default::default()
            },
        )
        .await?;
    let fresh = conditional(etag).await?;
    let new_etag = fresh.headers()[header::ETAG].to_str()?.to_owned();
    assert_eq!(json_body(fresh).await?["excerpt"], "Changed content");
    wiki.acl(parent.key, role, true).await?;
    let changed_acl = conditional(new_etag).await?;
    assert_eq!(changed_acl.status(), StatusCode::OK);
    let after_acl = changed_acl.headers()[header::ETAG].to_str()?.to_owned();
    let token = ApiTokenRepo::new(&wiki.repo)
        .create(&wiki.admin, reader, "Graph fixture", None)
        .await?;
    let auth = format!("Token {}:{}", token.token.token_id, token.secret);
    let api_url = format!("/api/pages/{}", page.key.id);
    let ajax = format!("/ajax/page/{}", page.key.id);
    assert_eq!(
        wiki.request(Method::GET, &api_url, &[("authorization", &auth)], String::new())
            .await?
            .status(),
        StatusCode::OK
    );
    assert_eq!(wiki.get(&ajax).await?.status(), StatusCode::OK);
    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &wiki.admin,
            page.key,
            &[EntityPermissionRule {
                role_id: role,
                view: true,
                create: false,
                update: true,
                delete: true,
            }],
            None,
        )
        .await?;
    let page_html = wiki.html(&path(&book, &page)).await?;
    assert!(page_html.contains("A Safe Preview"));
    let parent_props = crate::inertia_test::parse_props(&wiki.html(&path(&book, &parent)).await?)
        .ok_or("missing parent props")?;
    assert_eq!(parent_props["screen"]["new_sub_page_url"], json!(""));
    wiki.acl(parent.key, role, false).await?;
    let book_tree = json_body(wiki.get(&format!("/ajax/ui/nav/book/{}", book.key.id)).await?).await?;
    assert!(!book_tree.to_string().contains("Private Parent"));
    assert!(!book_tree.to_string().contains("A Safe Preview"));
    assert_eq!(conditional(after_acl).await?.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        json_body(
            wiki.get(&format!("/ajax/hover-preview/book/{}", book.key.id))
                .await?
        )
        .await?["excerpt"],
        "Graph handbook"
    );
    for method in [Method::GET, Method::PUT, Method::DELETE] {
        assert_eq!(
            wiki.request(
                method.clone(),
                &api_url,
                &[("authorization", &auth), ("content-type", "application/json")],
                json!({"name":"Hidden edit"}).to_string()
            )
            .await?
            .status(),
            StatusCode::NOT_FOUND,
            "{method} {api_url}"
        );
    }
    assert_eq!(wiki.get(&ajax).await?.status(), StatusCode::NOT_FOUND);
    for (method, route) in [
        (Method::PUT, path(&book, &page)),
        (Method::POST, format!("{}/parent", path(&book, &page))),
        (Method::PUT, format!("{ajax}/save-draft")),
        (Method::DELETE, ajax),
    ] {
        assert_eq!(
            wiki.request(
                method,
                &route,
                &[
                    ("x-csrf-token", CSRF),
                    ("content-type", "application/x-www-form-urlencoded")
                ],
                "name=Hidden+edit".to_owned()
            )
            .await?
            .status(),
            StatusCode::NOT_FOUND,
            "{route}"
        );
    }
    let (status, _) = wiki
        .ui_post_json(
            &format!("/ajax/ui/pages/{}/status", page.key.id),
            json!({"status": "verified"}),
        )
        .await?;
    assert!(matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN));
    assert!(
        wiki.repo
            .page_extension(page.key.id)
            .await?
            .ok_or("missing hierarchy")?
            .workflow_status
            .is_none()
    );
    let hidden = wiki.get(&path(&book, &page)).await?;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    assert!(!body(hidden).await?.contains("Private Parent"));
    let hidden = wiki.html(&format!("/books/{}", book.slug)).await?;
    assert!(!hidden.contains("Private Parent"));
    assert!(!hidden.contains("A Safe Preview"));
    Ok(())
}

#[tokio::test]
async fn mysql_preview_revalidates_content_acl_and_ancestors() -> Result {
    live(|f| async move { previews(&Wiki::mysql(&f, "https://example.test/wiki").await?, &f).await }).await
}

#[tokio::test]
async fn sqlite_preview_graph_and_status_facet_over_live_http() -> Result {
    let tmp = tempfile::tempdir()?;
    let pool = DbPool::connect(
        DbKind::Sqlite,
        &format!("sqlite://{}/wave2.db?mode=rwc", tmp.path().display()),
        4,
    )
    .await?;
    let prefix = TablePrefix::new("wave2_")?;
    schema::migrate_db(&pool, &prefix).await?;
    seed_admin(&pool, &prefix.quoted_table(DbKind::Sqlite, "users")).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}/wiki", listener.local_addr()?);
    let wiki = Wiki::new(Repository::new(pool, prefix), &origin).await?;
    let book = wiki.book("SQLite Notes").await?;
    let page = wiki.page(&book, "SQLite Page", "<p>SQLite preview</p>").await?;
    wiki.repo
        .set_page_status(&wiki.admin, page.key.id, Some(WorkflowStatus::Verified))
        .await?;
    let server = tokio::spawn(axum::serve(listener, wiki.router.clone()).into_future());
    let client = reqwest::Client::new();
    let cookie = format!("{}={SESSION}", wiki.cookie_name);
    let run = async {
        for (route, check) in [
            (
                format!("/ajax/hover-preview/page/{}", page.key.id),
                "SQLite preview",
            ),
            (format!("/ajax/graph/page/{}?hops=2", page.key.id), "SQLite Page"),
            ("/books?status=verified".into(), "SQLite Notes"),
        ] {
            let text = client
                .get(format!("{origin}{route}"))
                .header(header::COOKIE, &cookie)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            assert!(text.contains(check), "{route}: {text}");
        }
        Ok(())
    }
    .await;
    server.abort();
    run
}

#[tokio::test]
async fn mysql_wikilinks_backlinks_and_graph_exclude_hidden_hops() -> Result {
    live(|f| async move {
        let wiki = Wiki::mysql(&f, "https://example.test/wiki").await?;
        let book = wiki.book("Playbook").await?;
        let target = wiki.page(&book, "Target", "<p>Target</p>").await?;
        let _distant = wiki.page(&book, "Distant Secret", "<p>Secret</p>").await?;
        let middle = wiki.page(&book, "Middle", "<p>[[Distant Secret]]</p>").await?;
        let parent = wiki.page(&book, "Hidden Branch", "Hidden").await?;
        wiki.parent(&middle, &parent).await?;
        let source = wiki.repo.create_page(&wiki.admin, book.key.id, None, &PageInput {
            name:Some("Source"),
            markdown:Some(&format!("\\[[Target|escaped]] [[Target|{XSS_ESCAPED}]] [[Middle|hidden]] [[Missing]]\n\n`[[Target]]`\n\n```\n[[Target]]\n```\n\n<a href=\"/wiki/link/{}\" title=\"[[Target]]\">ordinary link</a>", target.key.id)),
            ..Default::default()
        }).await?.entity;
        let (reader, role) = wiki.reader().await?;
        wiki.acl(parent.key, role, false).await?;
        wiki.sign_in(reader).await?;
        let rendered = wiki.html(&path(&book, &source)).await?;
        {
            let prose_html = page_prose(&rendered)?;
            let prose = Document::fragment(prose_html.as_str());
            assert!(prose.text().contains("[[Target|escaped]]"), "{prose_html}");
            assert_eq!(prose.select("a.ox-wikilink").length(), 1);
            assert_eq!(prose.select("a.ox-wikilink").text().as_ref(), XSS_TEXT);
            assert_eq!(prose.select("img").length(), 0);
            assert_eq!(prose.select(".ox-wikilink-unresolved[data-state=unresolved]").length(), 2);
            assert_eq!(prose.select("a[title]").attr("title").as_deref(), Some("[[Target]]"));
            assert!(prose.select("a[title]").has_attr("data-ox-preview-id"));
            assert!(prose.select("pre code").text().contains("[[Target]]"));
        }
        let graph_url = format!("/ajax/graph/page/{}",source.key.id);
        let graph = json_body(wiki.get(&format!("{graph_url}?hops=2")).await?).await?;
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 2, "{graph}");
        assert_eq!(graph["edges"][0]["kind"], "both");
        assert!(graph["nodes"].as_array().unwrap().iter().all(|n| n["url"].as_str().unwrap().starts_with("/wiki/")));
        assert!(!graph.to_string().contains("Distant Secret"));
        assert_eq!(wiki.get(&format!("{graph_url}?hops=3")).await?.status(), StatusCode::BAD_REQUEST);
        let target_html = wiki.html(&path(&book, &target)).await?;
        let target_props = crate::inertia_test::parse_props(&target_html).ok_or("missing target props")?;
        assert_eq!(target_props["screen"]["backlinks"].as_array().map(Vec::len), Some(1));

        wiki.sign_in(1).await?;
        let mut outgoing = String::new();
        for i in 0..66 {
            let title = format!("Neighbor {i}");
            let content = match i {
                0 => "Neighbor",
                1 => "[[Neighbor 0]]",
                _ => "[[Neighbor 0]] [[Neighbor 1]]",
            };
            wiki.page(&book, &title, content).await?;
            outgoing.push_str(&format!("[[{title}]] "));
        }
        wiki.repo.update_page(&wiki.admin, source.key.id, &PageInput {
            html:Some(&outgoing), markdown:Some(""), ..Default::default()
        }).await?;
        let graph = json_body(wiki.get(&graph_url).await?).await?;
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 64);
        assert_eq!(graph["edges"].as_array().unwrap().len(), 63);
        let graph = json_body(wiki.get(&format!("{graph_url}?hops=2")).await?).await?;
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 64);
        assert_eq!(graph["edges"].as_array().unwrap().len(), 128);

        let original = wiki.page(&book, "Repeated Name", "<p>Original</p>").await?;
        let source = wiki.page(&book, "Repeated Links", "<p>[[Repeated Name|First]]</p>").await?;
        wiki.repo.update_page(&wiki.admin, original.key.id, &PageInput {
            name:Some("Renamed Original"), ..Default::default()
        }).await?;
        let replacement = wiki.page(&book, "Repeated Name", "<p>Replacement</p>").await?;
        wiki.repo.update_page(&wiki.admin, source.key.id, &PageInput {
            html:Some("<p>[[Repeated Name|First]] [[Repeated Name|Second]]</p>"), ..Default::default()
        }).await?;
        let repeated = wiki.html(&path(&book, &source)).await?;
        let repeated_prose = page_prose(&repeated)?;
        let doc = Document::fragment(repeated_prose.as_str());
        let links = doc.select("a.ox-wikilink");
        assert_eq!(links.length(), 2);
        let ids = links.nodes().iter().map(|a|
            a.attr("data-ox-preview-id").unwrap().parse::<u64>().unwrap()
        ).collect::<Vec<_>>();
        assert_eq!(ids, [original.key.id, replacement.key.id]);
        Ok(())
    }).await
}

#[tokio::test]
async fn mysql_wikilink_states_do_not_reveal_private_matches_or_trash() -> Result {
    live(|f| async move {
        let wiki = Wiki::mysql(&f, "https://example.test/wiki").await?;
        let source_book = wiki.book("Source book").await?;
        let one = wiki.book("One private book").await?;
        let two = wiki.book("Another private book").await?;
        wiki.page(&one, "Duplicate", "").await?;
        wiki.page(&two, "Duplicate", "").await?;
        let hidden_match = wiki.page(&source_book, "Shared Word", "").await?;
        let other_book = wiki.book("Visible alternative").await?;
        let alternative = wiki.page(&other_book, "Shared Word", "").await?;
        let private = wiki.page(&one, "Private", "").await?;
        let source = wiki
            .page(
                &source_book,
                "Link states",
                "[[Absent|none]] [[Duplicate|duplicates]] [[Private|trashed]] [[Shared Word|fallback]]",
            )
            .await?;
        let (reader, role) = wiki.reader().await?;
        wiki.acl(one.key, role, false).await?;
        wiki.acl(two.key, role, false).await?;
        wiki.sign_in(reader).await?;
        let route = path(&source_book, &source);
        wiki.acl(hidden_match.key, role, false).await?;
        let graph_url = format!("/ajax/graph/page/{}", source.key.id);
        let original_graph = json_body(wiki.get(&graph_url).await?).await?;
        let mut original_prose = None;
        for deleted in [false, true] {
            if deleted {
                for key in [private.key, hidden_match.key] {
                    TrashCan::new(&wiki.repo)
                        .soft_destroy_page(&wiki.admin, key.id)
                        .await?;
                }
            }
            let html = wiki.html(&route).await?;
            {
                let prose = page_prose(&html)?;
                let doc = Document::fragment(prose.as_str());
                let states = doc.select("span.ox-wikilink-unresolved[data-state=unresolved]");
                assert_eq!(states.length(), 3);
                let fallback = doc.select("a.ox-wikilink");
                assert_eq!(fallback.length(), 1);
                assert_eq!(
                    fallback.attr("data-ox-preview-id").as_deref(),
                    Some(alternative.key.id.to_string().as_str())
                );
                assert_eq!(original_prose.get_or_insert_with(|| prose.clone()), &prose);
            }
            let target = wiki.html(&path(&other_book, &alternative)).await?;
            let target_props = crate::inertia_test::parse_props(&target).ok_or("missing target props")?;
            assert_eq!(
                target_props["screen"]["backlinks"].as_array().map(Vec::len),
                Some(1)
            );
            assert_eq!(json_body(wiki.get(&graph_url).await?).await?, original_graph);
        }
        wiki.sign_in(1).await?;
        let html = wiki.html(&route).await?;
        let prose_str = page_prose(&html)?;
        let doc = Document::fragment(prose_str.as_str());
        assert_eq!(
            doc.select("[data-state=deleted]").text().as_ref(),
            "trashedfallback"
        );
        assert_eq!(doc.select("[data-state=ambiguous]").text().as_ref(), "duplicates");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mysql_status_library_and_sub_page_edits() -> Result {
    live(|f| async move {
        let wiki = Wiki::mysql(&f, "https://example.test/wiki").await?;
        let book = wiki.book("Quality Manual").await?;
        let other_book = wiki.book("Other Manual").await?;
        let parent = wiki.page(&book, "Start Here", "<p>Parent</p>").await?;
        let page = wiki.page(&book, "Acceptance", "<p>Child</p>").await?;
        let leaf_path = path(&book, &page);
        let parent_route = format!("{leaf_path}/parent");
        let body = format!("parent_page_id={}", parent.key.id);
        let no_csrf = wiki
            .request(
                Method::POST,
                &parent_route,
                &[("content-type", "application/x-www-form-urlencoded")],
                body.clone(),
            )
            .await?;
        assert_eq!(no_csrf.status().as_u16(), 419);
        assert!(wiki.post(&parent_route, &body).await?.status().is_redirection());
        let html = wiki.html(&leaf_path).await?;
        assert!(html.contains("Start Here"));
        let book_tree = json_body(wiki.get(&format!("/ajax/ui/nav/book/{}", book.key.id)).await?).await?;
        assert!(book_tree.to_string().contains("Start Here") && book_tree.to_string().contains("Acceptance"));
        assert_eq!(
            wiki.post(
                &format!("{}/parent", path(&book, &parent)),
                &format!("parent_page_id={}", page.key.id)
            )
            .await?
            .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let wrong_parent = wiki.page(&other_book, "Elsewhere", "Elsewhere").await?;
        assert_eq!(
            wiki.post(&parent_route, &format!("parent_page_id={}", wrong_parent.key.id))
                .await?
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(
            wiki.post(&parent_route, "parent_page_id=")
                .await?
                .status()
                .is_redirection()
        );
        let mut deepest = parent.clone();
        for i in 0..MAX_SUBPAGE_DEPTH {
            let next = wiki.page(&book, &format!("Depth {i}"), "nested").await?;
            wiki.parent(&next, &deepest).await?;
            deepest = next;
        }
        assert_eq!(
            wiki.post(&parent_route, &format!("parent_page_id={}", deepest.key.id))
                .await?
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let create = format!("/books/{}/create-page?parent_page={}", book.slug, parent.key.id);
        let form = wiki.html(&create).await?;
        let form_props = crate::inertia_test::parse_props(&form).ok_or("missing create props")?;
        assert_eq!(form_props["screen"]["parent_page"], json!(parent.key.id));
        let new = wiki
            .post(&create, "name=New+Nested&html=%3Cp%3EHello%3C%2Fp%3E")
            .await?;
        assert!(new.status().is_redirection(), "{}", new.status());
        let children = wiki
            .repo
            .sub_pages(&wiki.admin, parent.key.id, false)
            .await?
            .unwrap();
        assert!(children.iter().any(|e| e.name == "New Nested"));
        let status_url = format!("/ajax/ui/pages/{}/status", page.key.id);
        let (status, res) = wiki
            .ui_post_json(&status_url, json!({"status": "verified"}))
            .await?;
        assert_eq!(status, StatusCode::OK, "{res}");
        assert_eq!(
            wiki.repo
                .page_extension(page.key.id)
                .await?
                .unwrap()
                .workflow_status,
            Some(WorkflowStatus::Verified)
        );
        assert!(
            !wiki
                .repo
                .visible_page(&wiki.admin, page.key.id)
                .await?
                .unwrap()
                .draft
        );
        let (status, res) = wiki.ui_post_json(&status_url, json!({"status": "draft"})).await?;
        assert_eq!(status, StatusCode::OK, "{res}");
        assert_eq!(
            wiki.repo
                .page_extension(page.key.id)
                .await?
                .unwrap()
                .workflow_status,
            Some(WorkflowStatus::Draft)
        );
        assert!(
            !wiki
                .repo
                .visible_page(&wiki.admin, page.key.id)
                .await?
                .unwrap()
                .draft
        );
        assert_eq!(
            wiki.ui_post_json(&status_url, json!({"status": "verified"}))
                .await?
                .0,
            StatusCode::OK
        );
        let library = wiki.html("/books?status=verified").await?;
        let lib_props = crate::inertia_test::parse_props(&library).ok_or("missing library props")?;
        let books = lib_props["screen"]["books"]
            .as_array()
            .ok_or("missing screen.books")?;
        let verified_names: Vec<&str> = books
            .iter()
            .filter(|b| {
                b["statuses"]
                    .as_array()
                    .is_some_and(|st| st.iter().any(|v| v == "verified"))
            })
            .filter_map(|b| b["name"].as_str())
            .collect();
        assert_eq!(verified_names, vec!["Quality Manual"]);
        assert!(
            lib_props["screen"]["statusFacets"]
                .to_string()
                .contains("outdated")
        );
        let (reader, _) = wiki.reader().await?;
        wiki.sign_in(reader).await?;
        let readonly = wiki.html(&leaf_path).await?;
        let readonly_props = crate::inertia_test::parse_props(&readonly).ok_or("missing readonly props")?;
        assert_eq!(readonly_props["screen"]["page_menu"]["can_edit"], json!(false));
        assert_eq!(
            wiki.ui_post_json(&status_url, json!({"status": "draft"}))
                .await?
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            wiki.post(&parent_route, &body).await?.status(),
            StatusCode::FORBIDDEN
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn chromium_strict_csp_knowledge_graph() -> Result {
    let enabled = std::env::var("OXSHELF_WAVE2_BROWSER").as_deref() == Ok("1")
        || std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() == Ok("1")
        || std::env::var("OXSHELF_STRICT_CSP_TESTS").as_deref() == Ok("1");
    if !enabled {
        return Ok(());
    }
    let browser = std::env::var_os("CHROMIUM")
        .filter(|path| !path.is_empty())
        .ok_or("CHROMIUM env var is required when Wave 2 browser tests are enabled")?;
    if std::env::var("TEST_MYSQL_URL")
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
    {
        return Err("TEST_MYSQL_URL is required when Wave 2 browser tests are enabled".into());
    }
    live(move |f| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/wiki", listener.local_addr()?);
        let wiki = Wiki::mysql(&f, &url).await?;
        let book = wiki.book("Browser Manual").await?;
        wiki.book("Empty Manual").await?;
        let parent = wiki.page(&book, "Browser Parent", "<p>Parent</p>").await?;
        let target = wiki
            .page(&book, "Browser Target", &format!("<p>{XSS_ESCAPED}</p>"))
            .await?;
        // Pin updated_at outside the 60-second per-second relative-time window so
        // hover + focus ETag revalidation deterministically produces [200, 304].
        DbPool::from(f.pool.clone())
            .acquire()
            .await?
            .execute(
                Sql::new(sqlx::AssertSqlSafe(format!(
                    "UPDATE {} SET updated_at='2026-01-01 00:00:00' WHERE id=? AND type='page'",
                    f.table("entities")
                )))
                .bind(i64::try_from(target.key.id)?),
            )
            .await?;
        let source = wiki
            .page(
                &book,
                "Browser Child",
                "<p>Open [[Browser Target|Preview target]].</p>",
            )
            .await?;
        wiki.parent(&source, &parent).await?;
        let server = tokio::spawn(axum::serve(listener, wiki.router.clone()).into_future());
        let output = tokio::process::Command::new("node")
            .current_dir(ROOT)
            .env("CHROMIUM", browser)
            .args([
                "scripts/test-wave2-browser.mjs",
                &url,
                &wiki.cookie_name,
                SESSION,
                &path(&book, &source),
            ])
            .kill_on_drop(true)
            .output()
            .await;
        server.abort();
        let output = output?;
        print!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn subpage_form_requires_update_and_guest_action_opens_post_form() -> Result {
    live(|f| async move {
        let wiki = Wiki::mysql(&f, "https://example.test/wiki").await?;
        let book = wiki.book("Creation Guide").await?;
        let parent = wiki.page(&book, "Parent Page", "").await?;
        let (reader, _) = wiki.reader().await?;
        let form = format!("/books/{}/create-page?parent_page={}", book.slug, parent.key.id);
        let chapter = wiki
            .repo
            .create_chapter(
                &wiki.admin,
                book.key.id,
                &ContainerInput {
                    name: "A Chapter",
                    ..Default::default()
                },
            )
            .await?
            .entity;
        let chapter_parent = wiki
            .repo
            .create_page(
                &wiki.admin,
                book.key.id,
                Some(chapter.key.id),
                &PageInput {
                    name: Some("Chapter Parent"),
                    ..Default::default()
                },
            )
            .await?
            .entity;
        wiki.sign_in(reader).await?;
        assert!(!wiki.html(&path(&book, &parent)).await?.contains("New sub-page"));
        assert_eq!(wiki.get(&form).await?.status(), StatusCode::FORBIDDEN);

        let chapter_form = format!(
            "/books/{}/chapter/{}/create-page?parent_page={}",
            book.slug, chapter.slug, chapter_parent.key.id
        );
        assert!(
            !wiki
                .html(&path(&book, &chapter_parent))
                .await?
                .contains("New sub-page")
        );
        assert_eq!(wiki.get(&chapter_form).await?.status(), StatusCode::FORBIDDEN);
        SettingsRepo::new(&wiki.repo)
            .set("app-public", &json!(true))
            .await?;
        PermissionsUpdater::new(&wiki.repo)
            .update_entity_permissions(
                &wiki.admin,
                book.key,
                &[EntityPermissionRule {
                    role_id: 4,
                    view: true,
                    create: true,
                    update: true,
                    delete: false,
                }],
                None,
            )
            .await?;
        wiki.sessions.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf":CSRF, "flash":{}, "old":{}, "errors":{}
            }))?,
        )?;
        let page_html = wiki.html(&path(&book, &parent)).await?;
        let page_props = crate::inertia_test::parse_props(&page_html).ok_or("missing page props")?;
        assert_eq!(
            page_props["screen"]["new_sub_page_url"],
            json!(format!("/wiki{form}"))
        );
        let html = wiki.html(&form).await?;
        let create_page = crate::inertia_test::parse_page(&html).ok_or("missing PageCreate")?;
        assert_eq!(create_page["component"], "Wiki/PageCreate");
        assert_eq!(create_page["props"]["guest"], "true");
        assert_eq!(create_page["props"]["parent_page"], json!(parent.key.id));
        let post = format!("/books/{}/create-guest-page", book.slug);
        let response = wiki
            .post(&post, &format!("parent_page={}&name=Guest+Child", parent.key.id))
            .await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(
            response.headers()[header::LOCATION]
                .to_str()?
                .contains("/page/guest-child/edit")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn rest_projects_only_visible_default_templates_and_comments() -> Result {
    live(|f| async move {
        let wiki = Wiki::mysql(&f, "https://example.test/wiki").await?;
        let templates = wiki.book("Template book").await?;
        let ancestor = wiki.page(&templates, "Template parent", "").await?;
        let template = wiki
            .repo
            .create_page(
                &wiki.admin,
                templates.key.id,
                None,
                &PageInput {
                    name: Some("Example template"),
                    template: Some(true),
                    ..Default::default()
                },
            )
            .await?
            .entity;
        wiki.parent(&template, &ancestor).await?;
        let input = |name| ContainerInput {
            name,
            default_template_id: FieldUpdate::Set(Some(template.key.id)),
            ..Default::default()
        };
        let book = wiki
            .repo
            .create_book(&wiki.admin, &input("Book with default"))
            .await?
            .entity;
        let chapter = wiki
            .repo
            .create_chapter(&wiki.admin, book.key.id, &input("Chapter with default"))
            .await?
            .entity;
        let shelf = wiki
            .repo
            .create_shelf_with_books(
                &wiki.admin,
                &ContainerInput {
                    name: "Shelf with default",
                    ..Default::default()
                },
                &[book.key.id],
            )
            .await?
            .entity;
        let comment = oxshelf_core::collaboration::CommentRepo::new(&wiki.repo)
            .api_create(&wiki.admin, template.key.id, "<p>Discussion</p>", None, "")
            .await?;
        let (reader, role) = wiki.reader().await?;
        let token = ApiTokenRepo::new(&wiki.repo)
            .create(&wiki.admin, reader, "Graph access", None)
            .await?;
        let auth = format!("Token {}:{}", token.token.token_id, token.secret);
        let get = |route: String| {
            let wiki = &wiki;
            let auth = &auth;
            async move {
                wiki.request(Method::GET, &route, &[("authorization", auth)], String::new())
                    .await
            }
        };
        for visible in [true, false] {
            if !visible {
                wiki.acl(ancestor.key, role, false).await?;
            }
            let expected = if visible {
                json!(template.key.id)
            } else {
                Value::Null
            };
            for (resource, key) in [
                ("books", book.key),
                ("chapters", chapter.key),
                ("shelves", shelf.key),
            ] {
                let response = json_body(get(format!("/api/{resource}/{}", key.id)).await?).await?;
                let summary = if resource == "shelves" {
                    &response["books"][0]
                } else {
                    &response
                };
                assert_eq!(summary["default_template_id"], expected, "{resource}: {response}");
            }
        }
        let hidden = get(format!("/api/comments/{}", comment.id)).await?;
        let absent = get("/api/comments/999999".into()).await?;
        assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
        assert_eq!(hidden.status(), absent.status());
        assert_eq!(body(hidden).await?, body(absent).await?);
        wiki.sign_in(reader).await?;
        assert_eq!(
            wiki.get(&path(&templates, &template)).await?.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            wiki.get(&format!("/books/{}/page/absent", templates.slug))
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mysql_recycle_bin_destroy_confirmation_lists_nested_subpages() -> Result {
    live(|f| async move {
        let wiki = Wiki::mysql(&f, "https://example.test/wiki").await?;
        let book = wiki.book("Recycle Handbook").await?;
        let root = wiki.page(&book, "Root Deleted Page", "<p>Root</p>").await?;
        let child = wiki.page(&book, "Nested Child Page", "<p>Child</p>").await?;
        let grandchild = wiki
            .page(&book, "Nested Grandchild Page", "<p>Grandchild</p>")
            .await?;
        wiki.parent(&child, &root).await?;
        wiki.parent(&grandchild, &child).await?;

        let trash = TrashCan::new(&wiki.repo);
        // When a child was trashed independently before its parent, permanent
        // deletion destroys the full subtree while restoring the parent skips
        // the independent child subtree.
        let child_deletion_id = trash.soft_destroy_page(&wiki.admin, child.key.id).await?;
        let root_deletion_id = trash.soft_destroy_page(&wiki.admin, root.key.id).await?;

        let restore_confirm = wiki
            .html(&format!("/settings/recycle-bin/{root_deletion_id}/restore"))
            .await?;
        assert!(restore_confirm.contains("Root Deleted Page"), "{restore_confirm}");
        assert!(
            !restore_confirm.contains("Nested Child Page"),
            "{restore_confirm}"
        );
        assert!(
            !restore_confirm.contains("Nested Grandchild Page"),
            "{restore_confirm}"
        );

        let destroy_confirm = wiki
            .html(&format!("/settings/recycle-bin/{root_deletion_id}/destroy"))
            .await?;
        assert!(destroy_confirm.contains("Root Deleted Page"), "{destroy_confirm}");
        assert!(destroy_confirm.contains("Nested Child Page"), "{destroy_confirm}");
        assert!(
            destroy_confirm.contains("Nested Grandchild Page"),
            "{destroy_confirm}"
        );

        trash.restore_from_deletion(&wiki.admin, root_deletion_id).await?;
        trash
            .restore_from_deletion(&wiki.admin, child_deletion_id)
            .await?;

        let deletion_id = trash.soft_destroy_page(&wiki.admin, root.key.id).await?;

        let index = wiki.html("/settings/recycle-bin").await?;
        assert!(index.contains("Root Deleted Page"), "{index}");
        let index_props = crate::inertia_test::parse_props(&index).ok_or("missing recycle-bin props")?;
        assert!(
            index_props["deletions"].as_array().is_some_and(|list| list
                .iter()
                .any(|d| { d["deletable"]["pages"].as_array().map(Vec::len) == Some(2) })),
            "recycle bin missing 2 nested child pages: {index_props}"
        );

        let restore_all = wiki
            .html(&format!("/settings/recycle-bin/{deletion_id}/restore"))
            .await?;
        assert!(restore_all.contains("Root Deleted Page"), "{restore_all}");
        assert!(restore_all.contains("Nested Child Page"), "{restore_all}");
        assert!(restore_all.contains("Nested Grandchild Page"), "{restore_all}");

        let confirm = wiki
            .html(&format!("/settings/recycle-bin/{deletion_id}/destroy"))
            .await?;
        assert!(confirm.contains("Root Deleted Page"), "{confirm}");
        assert!(confirm.contains("Nested Child Page"), "{confirm}");
        assert!(confirm.contains("Nested Grandchild Page"), "{confirm}");

        let deleted = wiki
            .request(
                Method::DELETE,
                &format!("/settings/recycle-bin/{deletion_id}"),
                &[
                    ("content-type", "application/x-www-form-urlencoded"),
                    ("x-csrf-token", CSRF),
                ],
                format!("_token={CSRF}"),
            )
            .await?;
        assert!(deleted.status().is_redirection(), "{}", deleted.status());
        assert!(wiki.repo.entity(root.key).await?.is_none());
        assert!(wiki.repo.entity(child.key).await?.is_none());
        assert!(wiki.repo.entity(grandchild.key).await?.is_none());
        Ok(())
    })
    .await
}
