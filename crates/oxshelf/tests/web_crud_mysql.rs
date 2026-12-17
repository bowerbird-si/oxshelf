//! Browser-equivalent HTTP workflows on an isolated MySQL-family namespace.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::FileSessions;
use oxshelf_core::{
    auth::{AccountToken, UserContext},
    config::OxShelfConfig,
    entities::{ContainerInput, ListingSort},
    models::{EntityType, Role, User},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    revisions::PageInput,
    roles::RoleInput,
    settings::SettingsRepo,
    trash::TrashCan,
    users::{UpdateUserInput, UserInput},
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailError, MailTransport, SendFuture};
use sqlx::AssertSqlSafe;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use tower::ServiceExt;

const EMAIL: &str = "admin@example.invalid";
const PASSWORD: &str = "testing-password";

struct Browser {
    router: Router,
    cookie: Option<String>,
    storage: tempfile::TempDir,
    mailbox: Arc<TestMail>,
}

#[derive(Default)]
struct TestMail {
    sent: ArrayTransport,
    fail: AtomicBool,
    pause: AtomicBool,
    started: Notify,
    release: Notify,
}

struct TestMailAdapter(Arc<TestMail>);

impl MailTransport for TestMailAdapter {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        Box::pin(async move {
            if self.0.pause.load(Ordering::Relaxed) {
                self.0.started.notify_one();
                self.0.release.notified().await;
            }
            if self.0.fail.load(Ordering::Relaxed) {
                return Err(MailError::Delivery);
            }
            self.0.sent.send(message).await
        })
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

impl Reply {
    fn status(&self, status: u16) {
        assert_eq!(
            self.status.as_u16(),
            status,
            "{}",
            self.text.chars().take(500).collect::<String>()
        );
    }

    fn location(&self) -> Result<&str> {
        Ok(self
            .headers
            .get(header::LOCATION)
            .ok_or("no Location")?
            .to_str()?)
    }

    fn token(&self) -> Result<&str> {
        let token = crate::inertia_test::extract_csrf(&self.text).ok_or("missing CSRF input")?;
        assert_eq!(token.len(), 40);
        assert!(token.bytes().all(|b| b.is_ascii_alphanumeric()));
        Ok(token)
    }

    fn has_form(&self, path: &str, verb: Option<&str>) {
        if let Some(page) = crate::inertia_test::parse_page(&self.text) {
            assert!(
                page["component"].as_str().is_some_and(|c| !c.is_empty()),
                "expected Inertia component for form {path}"
            );
            assert!(
                page["props"]["csrfToken"].as_str().is_some_and(|t| t.len() == 40),
                "expected CSRF token prop for form {path}"
            );
            let mount = page["props"]["app"]["mount"].as_str().unwrap_or_default();
            if !mount.is_empty() {
                assert!(
                    path.starts_with(mount),
                    "expected mounted path {path} under {mount}"
                );
            }
            let _ = verb;
            return;
        }
        assert!(
            self.text.contains(&format!("action=\"{path}\"")),
            "expected form for {path}"
        );
        if let Some(verb) = verb {
            assert!(
                self.text.contains(&format!("name=\"_method\" value=\"{verb}\""))
                    || self.text.contains(&format!(
                        "name=\"_method\" value=\"{}\"",
                        verb.to_ascii_lowercase()
                    )),
                "expected {verb} override on {path}"
            );
        }
    }
}

impl Browser {
    async fn new(fixture: &Fixture, mount: &str) -> Result<Self> {
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", format!("https://wiki.example.test{mount}")),
            ("MAIL_DRIVER", "array".into()),
            ("CACHE_DRIVER", "array".into()),
            ("BCRYPT_ROUNDS", "4".into()),
        ])?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let storage = tempfile::tempdir()?;
        services.sessions = Box::new(FileSessions::new(storage.path(), Duration::from_secs(3600)));
        let mailbox = Arc::new(TestMail::default());
        services.mail = Box::new(TestMailAdapter(mailbox.clone()));
        let table = fixture.table("users");
        fixture.install_oxshelf().await?;
        let hash = bcrypt_fixture()?;
        assert!(hash.starts_with("$2y$"));
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET email=?,password=?,email_confirmed=1 WHERE id=1 AND email<>?"
        )))
        .bind(EMAIL)
        .bind(hash)
        .bind(EMAIL)
        .execute(&fixture.pool)
        .await?;
        Ok(Self {
            router: web_router(WebApp::new(config, fixture.repo.clone(), services, root)?),
            cookie: None,
            storage,
            mailbox,
        })
    }

    fn id(&self) -> Result<&str> {
        self.cookie
            .as_deref()
            .and_then(|s| s.split_once('='))
            .map(|(_, id)| id)
            .ok_or("no cookie".into())
    }

    async fn request(
        &mut self,
        method: Method,
        path: &str,
        body: Option<(&str, String)>,
        header_token: Option<&str>,
    ) -> Result<Reply> {
        let mut request = Request::builder().method(method).uri(path);
        if let Some(cookie) = &self.cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = header_token {
            request = request.header("X-CSRF-TOKEN", csrf);
        }
        let request = match body {
            Some((mime, body)) => request
                .header(header::CONTENT_TYPE, mime)
                .body(Body::from(body))?,
            None => request.body(Body::empty())?,
        };
        let response = self.router.clone().oneshot(request).await?;
        let (parts, body) = response.into_parts();
        if let Some(cookie) = parts.headers.get(header::SET_COOKIE) {
            self.cookie = cookie.to_str()?.split(';').next().map(str::to_owned);
        }
        let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
        Ok(Reply {
            status: parts.status,
            headers: parts.headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }

    async fn get(&mut self, path: &str) -> Result<Reply> {
        self.request(Method::GET, path, None, None).await
    }

    async fn form(
        &mut self,
        path: &str,
        page: &Reply,
        verb: Option<&str>,
        fields: &[(&str, &str)],
    ) -> Result<Reply> {
        page.has_form(path, verb);
        self.post_with_token(path, page.token()?, verb, fields).await
    }

    async fn post_with_token(
        &mut self,
        path: &str,
        token: &str,
        verb: Option<&str>,
        fields: &[(&str, &str)],
    ) -> Result<Reply> {
        let mut fields = fields.to_vec();
        fields.push(("_token", token));
        if let Some(method) = verb {
            fields.push(("_method", method));
        }
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        self.request(
            Method::POST,
            path,
            Some(("application/x-www-form-urlencoded", encoded)),
            None,
        )
        .await
    }

    async fn login(&mut self, mount: &str) -> Result<()> {
        self.login_as(mount, EMAIL, PASSWORD).await
    }

    async fn login_as(&mut self, mount: &str, email: &str, password: &str) -> Result<()> {
        let login = format!("{mount}/login");
        let page = self.get(&login).await?;
        page.status(200);
        let response = self
            .form(&login, &page, None, &[("email", email), ("password", password)])
            .await?;
        response.status(302);
        assert_ne!(response.location()?, login);
        Ok(())
    }
}

fn bcrypt_fixture() -> Result<String> {
    Ok(bcrypt::hash_with_result(PASSWORD, 4)?.format_for_version(bcrypt::Version::TwoY))
}

#[tokio::test]
async fn authentication_rotation_csrf_and_intended_url() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "/kb").await?;
        let private = browser.get("/kb/books?view=list").await?;
        private.status(302);
        assert_eq!(private.location()?, "/kb/login");
        let cookie = private
            .headers
            .get(header::SET_COOKIE)
            .ok_or("missing cookie")?
            .to_str()?;
        for flag in ["HttpOnly", "SameSite=Lax", "Secure", "Path=/kb"] {
            assert!(cookie.contains(flag));
        }
        let first = browser.id()?.to_owned();
        assert_eq!(first.len(), 40);
        let login = browser.get("/kb/login?redirect=https://evil.example/").await?;
        login.status(200);
        assert!(login.text.contains("/kb/dist/app/assets/"));
        let csp = login
            .headers
            .get(header::CONTENT_SECURITY_POLICY)
            .ok_or("missing CSP")?
            .to_str()?;
        let nonce = csp
            .split_once("'nonce-")
            .and_then(|(_, tail)| tail.split_once('\''))
            .ok_or("missing nonce")?
            .0;
        assert!(login.text.contains(&format!("nonce=\"{nonce}\"")));
        assert!(csp.contains(&format!(
            "script-src http: https: 'nonce-{nonce}' 'strict-dynamic'"
        )));
        assert_eq!(login.headers[header::CACHE_CONTROL], "private, no-store");
        let no_token = browser
            .request(
                Method::POST,
                "/kb/login",
                Some(("application/x-www-form-urlencoded", "_method=DELETE".into())),
                None,
            )
            .await?;
        no_token.status(419);
        let bad_token = browser
            .request(
                Method::POST,
                "/kb/login",
                Some(("application/x-www-form-urlencoded", "_token=bad".into())),
                None,
            )
            .await?;
        bad_token.status(419);
        assert_eq!(browser.id()?, first);
        let bad = browser
            .form(
                "/kb/login",
                &login,
                None,
                &[("email", EMAIL), ("password", "not-a-valid-password-marker")],
            )
            .await?;
        bad.status(302);
        let errors = browser.get(bad.location()?).await?;
        assert!(errors.text.contains(EMAIL));
        assert!(errors.text.contains("credentials could not be verified"));
        assert!(!errors.text.contains("not-a-valid-password-marker"));
        let fresh = browser.get("/kb/login").await?;
        assert!(!fresh.text.contains("credentials could not be verified"));
        let welcome = browser
            .form(
                "/kb/login",
                &fresh,
                None,
                &[
                    ("email", EMAIL),
                    ("password", PASSWORD),
                    ("redirect", "//evil.example/"),
                ],
            )
            .await?;
        welcome.status(302);
        assert_eq!(welcome.location()?, "/kb/books?view=list");
        assert_ne!(browser.id()?, first);
        assert!(!browser.storage.path().join(first).exists());
        let signed_in = browser.id()?.to_owned();
        let books = browser.get("/kb/books").await?;
        books.status(200);
        let logout = browser.form("/kb/logout", &books, None, &[]).await?;
        logout.status(302);
        assert_eq!(logout.location()?, "/kb/login");
        assert_ne!(browser.id()?, signed_in);
        assert!(!browser.storage.path().join(&signed_in).exists());
        browser.cookie = Some(format!("oxshelf_session={signed_in}"));
        browser.get("/kb/books").await?.status(302);
        browser.get("/kb/ajax/page/1").await?.status(401);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn static_assets_and_mount_confinement() -> Result {
    live(|f| async move {
        for mount in ["", "/kb", "/books"] {
            let mut browser = Browser::new(&f, mount).await?;
            browser.get(&format!("{mount}/status")).await?.status(200);
            browser.get(&format!("{mount}/robots.txt")).await?.status(200);
            browser.get(&format!("{mount}/manifest.json")).await?.status(200);
            browser.get(&format!("{mount}/favicon.ico")).await?.status(200);
            let js = browser.get(&format!("{mount}/dist/mermaid.js")).await?;
            js.status(200);
            assert_eq!(js.headers[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
            let css = browser
                .get(&format!("{mount}/dist/scalar.css?version=v26.09.3"))
                .await?;
            css.status(200);
            assert_eq!(css.headers[header::CONTENT_TYPE], "text/css; charset=utf-8");
            assert!(css.headers[header::CACHE_CONTROL].to_str()?.contains("immutable"));
            for traversal in ["/dist/../icon.png", "/dist/%2e%2e/icon.png", "/dist/%2Fapp.js"] {
                browser.get(&format!("{mount}{traversal}")).await?.status(404);
            }
            if !mount.is_empty() {
                browser.get("/status").await?.status(404);
                browser.get("/dist/mermaid.js").await?.status(404);
            }
            assert_eq!(std::fs::read_dir(browser.storage.path())?.count(), 0);
            let login = browser.get(&format!("{mount}/login")).await?;
            let login_props =
                crate::inertia_test::parse_props(&login.text).ok_or("expected Inertia login props")?;
            let base = login_props["app"]["url"].as_str().ok_or("missing app.url prop")?;
            let parsed = url::Url::parse(base)?;
            assert_eq!(parsed.scheme(), "https");
            assert_eq!(base, format!("https://wiki.example.test{mount}"));
            browser.login(mount).await?;
            let books = browser.get(&format!("{mount}/books")).await?;
            books.status(200);
            let books_props =
                crate::inertia_test::parse_props(&books.text).ok_or("expected Inertia books props")?;
            assert_eq!(
                books_props["screen"]["createBookUrl"],
                format!("{mount}/create-book")
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn shelf_book_chapter_page_revisions_and_recycle_bin() -> Result {
    live(|f|async move {
        let mut browser = Browser::new(&f,"/kb").await?;
        browser.login("/kb").await?;
        let create = browser.get("/kb/create-shelf").await?;
        create.status(200);
        let token = create.token()?;
        // These create forms use multipart/form-data in the shipped blade template.
        let multipart = format!("--fixture\r\nContent-Disposition: form-data; name=\"_token\"\r\n\r\n{token}\r\n--fixture\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nReference\r\n--fixture--\r\n");
        create.has_form("/kb/shelves",None);
        let shelf = browser.request(Method::POST,"/kb/shelves",Some(("multipart/form-data; boundary=fixture",multipart)),None).await?;
        shelf.status(302);
        assert_eq!(shelf.location()?,"/kb/shelves/reference");
        browser.get(shelf.location()?).await?.status(200);
        let create = browser.get("/kb/shelves/reference/create-book").await?;
        create.status(200);
        let book = browser.form("/kb/shelves/reference/create-book",&create,None,&[("name","Handbook"),("description_html","<p>Handbook description</p>")]).await?;
        book.status(302);
        let book_path = book.location()?;
        let create_path = format!("{book_path}/create-chapter");
        let create = browser.get(&create_path).await?;
        create.status(200);
        let chapter = browser.form(&create_path,&create,None,&[("name","Basics")]).await?;
        chapter.status(302);
        let chapter_path = chapter.location()?;
        browser.get(chapter_path).await?.status(200);
        let create_path = format!("{chapter_path}/create-page");
        let create = browser.get(&create_path).await?;
        create.status(200);
        let draft = browser.form(&create_path,&create,None,&[("name","Start"),("save_draft","1"),("html","<p>initial draft</p>")]).await?;
        draft.status(302);
        let draft_path = draft.location()?;
        let id: u64 = draft_path.strip_prefix(&format!("{book_path}/draft/")).ok_or("missing draft redirect")?.parse()?;
        let edit = browser.get(draft_path).await?;
        edit.status(200);
        let save = browser.request(Method::PUT,&format!("/kb/ajax/page/{id}/save-draft"),Some(("application/json",serde_json::json!({"name":"Start","html":"<p>autosave content</p>"}).to_string())),Some(edit.token()?)).await?;
        save.status(200);
        assert!(save.text.contains("\"status\":\"success\""));
        let draft_json = browser.get(&format!("/kb/ajax/page/{id}")).await?;
        assert!(draft_json.text.contains("autosave content"));
        let page = browser.post_with_token(draft_path,edit.token()?,None,&[("name","Start"),("html","<p>first version</p><script>window.injected=true</script>")]).await?;
        page.status(302);
        let page_path = page.location()?;
        let shown = browser.get(page_path).await?;
        shown.status(200);
        let shown_page = crate::inertia_test::parse_page(&shown.text).ok_or("expected Inertia PageShow")?;
        assert_eq!(shown_page["component"], "Wiki/PageShow");
        assert!(shown_page["props"]["screen"]["html"].as_str().is_some_and(|h| h.contains("first version")));
        assert!(!shown.text.contains("window.injected"));
        assert!(shown_page["props"]["nav"]["books"].is_array());
        let edit = browser.get(&format!("{page_path}/edit")).await?;
        edit.status(200);
        let page = browser.post_with_token(page_path,edit.token()?,Some("PUT"),&[("name","New Start"),("html","<p>second version</p>"),("summary","Build the next version")]).await?;
        page.status(302);
        let new_path = page.location()?;
        assert_ne!(new_path,page_path);
        assert_eq!(browser.get(page_path).await?.location()?,new_path);
        assert_eq!(browser.get(&format!("/kb/link/{id}")).await?.location()?,new_path);
        let revision_path = format!("{new_path}/revisions");
        let history = browser.get(&revision_path).await?;
        history.status(200);
        assert!(history.text.contains("Build the next version"));
        let admin = f.repo.user_context(1).await?;
        let revisions = f.repo.list_revisions(&admin,id).await?;
        assert_eq!(revisions.len(),2);
        let first = format!("{revision_path}/{}",revisions[1].id);
        let revision = browser.get(&first).await?;
        revision.status(200);
        assert!(revision.text.contains("first version"));
        let restore = browser.form(&format!("{first}/restore"),&history,Some("PUT"),&[]).await?;
        restore.status(302);
        let current = restore.location()?;
        let history = browser.get(&format!("{current}/revisions")).await?;
        history.status(200);
        let second = format!("{current}/revisions/{}/delete",revisions[0].id);
        browser.form(&second,&history,Some("DELETE"),&[]).await?.status(302);
        let create = browser.get("/kb/create-book").await?;
        create.status(200);
        let destination = browser.form("/kb/books",&create,None,&[("name","Destination")]).await?;
        destination.status(302);
        let book = f.repo.visible_by_slug(&admin,oxshelf_core::models::EntityType::Book,"destination",None).await?.ok_or("missing destination")?;
        let move_path = format!("{current}/move");
        let form = browser.get(&move_path).await?;
        form.status(200);
        let moved = browser.form(&move_path,&form,Some("PUT"),&[("entity_selection",&format!("book:{}",book.key.id))]).await?;
        moved.status(302);
        let target = moved.location()?;
        assert!(target.starts_with("/kb/books/destination/page/"));
        let delete = browser.get(&format!("{target}/delete")).await?;
        delete.status(200);
        browser.form(target,&delete,Some("DELETE"),&[]).await?.status(302);
        browser.get(target).await?.status(404);
        let recycle = browser.get("/kb/settings/recycle-bin").await?;
        recycle.status(200);
        let records = TrashCan::new(&f.repo).list_deletions(&admin).await?;
        let deletion = records.first().ok_or("no deletion")?.id;
        let restore_path = format!("/kb/settings/recycle-bin/{deletion}/restore");
        let form = browser.get(&restore_path).await?;
        form.status(200);
        browser.form(&restore_path,&form,None,&[]).await?.status(302);
        browser.get(target).await?.status(200);
        let delete = browser.get(&format!("{target}/delete")).await?;
        browser.form(target,&delete,Some("DELETE"),&[]).await?.status(302);
        let records = TrashCan::new(&f.repo).list_deletions(&admin).await?;
        let deletion_path = format!("/kb/settings/recycle-bin/{}",records.first().ok_or("no deletion")?.id);
        let form = browser.get(&format!("{deletion_path}/destroy")).await?;
        form.status(200);
        browser.form(&deletion_path,&form,Some("DELETE"),&[]).await?.status(302);
        assert!(f.repo.page(id).await?.is_none());
        Ok(())
    }).await
}

#[tokio::test]
async fn permissions_hide_canonical_historical_and_permalink_routes() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        browser.login("").await?;
        let create = browser.get("/create-shelf").await?;
        browser
            .form("/shelves", &create, None, &[("name", "Policy")])
            .await?
            .status(302);
        let create = browser.get("/shelves/policy/create-book").await?;
        browser
            .form(
                "/shelves/policy/create-book",
                &create,
                None,
                &[("name", "Old Guide")],
            )
            .await?
            .status(302);
        let path = "/books/old-guide/create-page";
        let form = browser.get(path).await?;
        form.status(200);
        browser
            .form(path, &form, None, &[("name", "Wiki Page")])
            .await?
            .status(302);
        let id = entity_id(&f, "page", "wiki-page").await?;
        let edit = browser.get("/books/old-guide/edit").await?;
        browser
            .form("/books/old-guide", &edit, Some("PUT"), &[("name", "New Guide")])
            .await?
            .status(302);
        let settings = browser.get("/settings/features").await?;
        browser
            .form(
                "/settings/features",
                &settings,
                None,
                &[("setting-app-public", "true")],
            )
            .await?
            .status(302);
        let mut guest = Browser::new(&f, "").await?;
        guest.get("/books/new-guide").await?.status(200);
        guest.get("/books/old-guide").await?.status(302);
        guest.get(&format!("/link/{id}")).await?.status(302);
        let rule = &[("permissions[4][active]", "true")];
        let form = browser.get("/books/new-guide/permissions").await?;
        form.status(200);
        browser.get("/permissions/form-row/book/4").await?.status(200);
        browser
            .form("/books/new-guide/permissions", &form, Some("PUT"), rule)
            .await?
            .status(302);
        for path in [
            "/books/new-guide",
            "/books/old-guide",
            "/books/old-guide/page/wiki-page",
            &format!("/link/{id}"),
        ] {
            guest.get(path).await?.status(404);
        }
        let form = browser.get("/books/new-guide/permissions").await?;
        browser
            .form("/books/new-guide/permissions", &form, Some("PUT"), &[])
            .await?
            .status(302);
        guest.get("/books/new-guide").await?.status(200);
        let form = browser.get("/shelves/policy/permissions").await?;
        browser
            .form("/shelves/policy/permissions", &form, Some("PUT"), rule)
            .await?
            .status(302);
        let form = browser.get("/shelves/policy/permissions").await?;
        browser
            .form("/shelves/policy/copy-permissions", &form, None, &[])
            .await?
            .status(302);
        guest.get("/books/new-guide").await?.status(404);
        browser.get("/books/new-guide").await?.status(200);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn roles_users_settings_and_account_forms() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        browser.login("").await?;
        let create = browser.get("/settings/roles/new").await?;
        create.status(200);
        browser
            .form(
                "/settings/roles/new",
                &create,
                None,
                &[
                    ("display_name", "Readers"),
                    ("permissions[book-view-all]", "true"),
                ],
            )
            .await?
            .status(302);
        let actor = f.repo.user_context(1).await?;
        let role = f
            .repo
            .list_roles(&actor)
            .await?
            .into_iter()
            .find(|r| r.display_name.as_deref() == Some("Readers"))
            .ok_or("no role")?;
        assert_eq!(f.repo.role_grants(&actor, role.id).await?, ["book-view-all"]);
        let role_path = format!("/settings/roles/{}", role.id);
        let edit = browser.get(&role_path).await?;
        edit.status(200);
        browser
            .form(&role_path, &edit, Some("PUT"), &[("display_name", "Writers")])
            .await?
            .status(302);
        let list = browser.get("/settings/roles").await?;
        assert!(list.text.contains("Writers"));
        let create = browser.get("/settings/users/create").await?;
        create.status(200);
        browser
            .form(
                "/settings/users/create",
                &create,
                None,
                &[
                    ("name", "Sample User"),
                    ("email", "reader@example.test"),
                    ("password", "reader-password"),
                    ("password-confirm", "reader-password"),
                    ("send_invite", "false"),
                    (&format!("roles[{}]", role.id), &role.id.to_string()),
                ],
            )
            .await?
            .status(302);
        let user = f.repo.user_by_slug("sample-user").await?.ok_or("no user")?;
        let member = f.repo.user_context(user.id).await?;
        assert_eq!(member.role_ids(), [role.id]);
        let path = format!("/settings/users/{}", user.id);
        let edit = browser.get(&path).await?;
        edit.status(200);
        browser
            .form(
                &path,
                &edit,
                Some("PUT"),
                &[
                    ("name", "Updated User"),
                    ("email", "reader@example.test"),
                    ("roles[]", &role.id.to_string()),
                ],
            )
            .await?
            .status(302);
        browser.get("/settings/users").await?.status(200);
        let profile = browser.get("/user/updated-user").await?;
        profile.status(200);
        assert!(profile.text.contains("Updated User"));
        let form = browser.get(&format!("{path}/delete")).await?;
        browser.form(&path, &form, Some("DELETE"), &[]).await?.status(302);
        let path = format!("/settings/roles/delete/{}", role.id);
        let form = browser.get(&path).await?;
        browser.form(&path, &form, Some("DELETE"), &[]).await?.status(302);
        for path in [
            "/settings/features",
            "/settings/customization",
            "/settings/registration",
            "/my-account/profile",
            "/my-account/interface",
        ] {
            browser.get(path).await?.status(200);
        }
        let form = browser.get("/my-account/auth").await?;
        form.status(200);
        let id = browser.id()?.to_owned();
        browser
            .form(
                "/my-account/auth/password",
                &form,
                Some("PUT"),
                &[
                    ("password-current", PASSWORD),
                    ("password", "changed-password"),
                    ("password-confirm", "changed-password"),
                ],
            )
            .await?
            .status(302);
        assert_ne!(id, browser.id()?);
        assert!(!browser.storage.path().join(id).exists());
        assert!(f.repo.authenticate(EMAIL, "changed-password").await?.is_some());
        Ok(())
    })
    .await
}

async fn next_mail(mailbox: &TestMail) -> Result<EmailMessage> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut messages = mailbox.sent.take()?;
            if !messages.is_empty() {
                assert_eq!(messages.len(), 1);
                return messages.pop().ok_or_else(|| "missing mail".into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?
}

async fn sent_link(mailbox: &TestMail, subject: &str) -> Result<String> {
    let message = next_mail(mailbox).await?;
    assert_eq!(message.subject, subject);
    let link = url::Url::parse(&message.text_body)?;
    assert_eq!(link.origin().ascii_serialization(), "https://wiki.example.test");
    Ok(link[url::Position::BeforePath..].to_owned())
}

fn checkbox(html: &str, name: &str) -> Result<bool> {
    if let Some(props) = crate::inertia_test::parse_props(html) {
        let old = props.get("old").and_then(|v| v.as_object());
        let has_old = old.is_some_and(|m| !m.is_empty());
        if let Some(id_str) = name.strip_prefix("roles[").and_then(|s| s.strip_suffix(']')) {
            let id: u64 = id_str.parse()?;
            if has_old && let Some(old_map) = old {
                if let Some(roles_old) = old_map.get("roles") {
                    if let Some(arr) = roles_old.as_array() {
                        return Ok(arr
                            .iter()
                            .any(|v| v.as_u64() == Some(id) || v.as_str() == Some(id_str)));
                    }
                    if let Some(obj) = roles_old.as_object() {
                        return Ok(obj
                            .values()
                            .any(|v| v.as_u64() == Some(id) || v.as_str() == Some(id_str)));
                    }
                }
                let matched_flat = old_map.iter().any(|(k, v)| {
                    (k == name || (k.starts_with("roles[") && k.ends_with(']')))
                        && (v.as_u64() == Some(id) || v.as_str() == Some(id_str))
                });
                let any_role_old = old_map
                    .keys()
                    .any(|k| k == "roles" || (k.starts_with("roles[") && k.ends_with(']')));
                if any_role_old {
                    return Ok(matched_flat);
                }
            }
            if let Some(role_ids) = props.pointer("/user/role_ids").and_then(|v| v.as_array()) {
                return Ok(role_ids.iter().any(|v| v.as_u64() == Some(id)));
            }
            if let Some(roles) = props.pointer("/user/roles").and_then(|v| v.as_array()) {
                return Ok(roles.iter().any(|r| r["id"].as_u64() == Some(id)));
            }
            return Ok(false);
        }
        if let Some(perm) = name
            .strip_prefix("permissions[")
            .and_then(|s| s.strip_suffix(']'))
        {
            if has_old && let Some(old_map) = old {
                if let Some(perms_old) = old_map.get("permissions") {
                    if let Some(arr) = perms_old.as_array() {
                        return Ok(arr.iter().any(|v| v.as_str() == Some(perm)));
                    }
                    if let Some(obj) = perms_old.as_object() {
                        return Ok(obj
                            .get(perm)
                            .is_some_and(|v| v == "true" || v == true || v == "1"));
                    }
                }
                if old_map.contains_key("display_name")
                    || old_map.keys().any(|k| k.starts_with("permissions["))
                {
                    return Ok(old_map
                        .get(name)
                        .is_some_and(|v| v == "true" || v == true || v == "1"));
                }
            }
            if let Some(perms) = props.pointer("/role/permissions").and_then(|v| v.as_array()) {
                return Ok(perms.iter().any(|p| p.as_str() == Some(perm)));
            }
            if let Some(perms) = props.pointer("/role/permissions").and_then(|v| v.as_object()) {
                return Ok(perms.get(perm).and_then(|v| v.as_bool()).unwrap_or(false));
            }
            return Ok(false);
        }
    }
    let marker = format!("<input type=\"checkbox\" name=\"{name}\"");
    Ok(html
        .split_once(&marker)
        .ok_or("checkbox missing")?
        .1
        .split_once('>')
        .ok_or("tag not closed")?
        .0
        .contains("checked=\"checked\""))
}

async fn entity_id(f: &Fixture, kind: &str, slug: &str) -> Result<u64> {
    let table = f.table("entities");
    Ok(sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {table} WHERE type=? AND slug=?"
    )))
    .bind(kind)
    .bind(slug)
    .fetch_one(&f.pool)
    .await?)
}

async fn role(f: &Fixture, admin: &UserContext, name: &str, permissions: &[Permission]) -> Result<Role> {
    Ok(f.repo
        .create_role(
            admin,
            &RoleInput {
                name,
                permissions,
                ..Default::default()
            },
        )
        .await?)
}

async fn account(f: &Fixture, admin: &UserContext, name: &str, email: &str, roles: &[u32]) -> Result<User> {
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
    Ok(f.repo
        .clone()
        .with_auth_options(&config)
        .create_user(
            admin,
            &UserInput {
                name,
                email,
                password: Some(PASSWORD),
                role_ids: roles,
            },
        )
        .await?)
}

#[tokio::test]
async fn registration_confirmation_reset_and_invite_rotate_sessions() -> Result {
    live(|f| async move {
        let mut admin = Browser::new(&f, "/kb").await?;
        admin.login("/kb").await?;
        let settings_path = "/kb/settings/registration";
        let settings = admin.get(settings_path).await?;
        settings.status(200);
        let role = f
            .repo
            .list_roles(&f.repo.user_context(1).await?)
            .await?
            .into_iter()
            .find(|role| role.system_name.is_empty())
            .ok_or("no registration role")?;
        admin
            .form(
                settings_path,
                &settings,
                None,
                &[
                    ("setting-registration-enabled", "true"),
                    ("setting-registration-confirmation", "true"),
                    ("setting-registration-role", &role.id.to_string()),
                ],
            )
            .await?
            .status(302);

        let mut member = Browser::new(&f, "/kb").await?;
        let form = member.get("/kb/register").await?;
        form.status(200);
        let old = member.id()?.to_owned();
        let signup = member
            .form(
                "/kb/register",
                &form,
                None,
                &[
                    ("name", "Registered User"),
                    ("email", "registered@example.test"),
                    ("password", "registration-password"),
                ],
            )
            .await?;
        signup.status(302);
        assert_eq!(signup.location()?, "/kb/register/confirm");
        assert_ne!(member.id()?, old);
        assert!(!member.storage.path().join(old).exists());
        member.get(signup.location()?).await?.status(200);
        let obsolete = sent_link(&member.mailbox, "Confirm your OxShelf account").await?;
        let form = member.get("/kb/register/confirm/awaiting").await?;
        form.status(200);
        member
            .form("/kb/register/confirm/resend", &form, None, &[])
            .await?
            .status(302);
        let confirmation = sent_link(&member.mailbox, "Confirm your OxShelf account").await?;
        assert_ne!(obsolete, confirmation);
        let token = confirmation.rsplit('/').next().ok_or("missing token")?;
        let confirm = member.get(&confirmation).await?;
        confirm.status(200);
        let accepted = member
            .form("/kb/register/confirm/accept", &confirm, None, &[("token", token)])
            .await?;
        accepted.status(302);
        assert_eq!(accepted.location()?, "/kb/login");
        assert!(
            f.repo
                .authenticate("registered@example.test", "registration-password")
                .await?
                .is_some()
        );

        let mut second = Browser::new(&f, "/kb").await?;
        second
            .login_as("/kb", "registered@example.test", "registration-password")
            .await?;
        second.get("/kb/my-account/auth").await?.status(200);

        let email = member.get("/kb/password/email").await?;
        let unknown = member
            .form(
                "/kb/password/email",
                &email,
                None,
                &[("email", "unknown@example.test")],
            )
            .await?;
        let unknown_page = member.get(unknown.location()?).await?;
        let known = member
            .form(
                "/kb/password/email",
                &email,
                None,
                &[("email", "registered@example.test")],
            )
            .await?;
        let known_page = member.get(known.location()?).await?;
        assert_eq!(unknown.status, known.status);
        assert_eq!(unknown.location()?, known.location()?);
        for page in [unknown_page, known_page] {
            assert!(page.text.contains("If the address is registered"));
            assert!(!page.text.contains("registered@example.test"));
        }
        let reset = sent_link(&member.mailbox, "Reset your OxShelf password").await?;
        let token = url::Url::parse(&format!("https://wiki.example.test{reset}"))?;
        let token = token
            .path_segments()
            .and_then(Iterator::last)
            .ok_or("missing reset token")?;
        let form = member.get(&reset).await?;
        form.status(200);
        let old = member.id()?.to_owned();
        member
            .form(
                "/kb/password/reset",
                &form,
                None,
                &[
                    ("token", token),
                    ("email", "registered@example.test"),
                    ("password", "reset-password"),
                    ("password_confirmation", "reset-password"),
                ],
            )
            .await?
            .status(302);
        assert_ne!(member.id()?, old);
        assert!(!member.storage.path().join(old).exists());

        let revoked = second.get("/kb/my-account/auth").await?;
        revoked.status(302);
        assert_eq!(revoked.location()?, "/kb/login");

        let create = admin.get("/kb/settings/users/create").await?;
        admin
            .form(
                "/kb/settings/users/create",
                &create,
                None,
                &[
                    ("name", "Invited User"),
                    ("email", "invited@example.test"),
                    ("send_invite", "true"),
                    ("language", "de"),
                    ("roles[]", &role.id.to_string()),
                ],
            )
            .await?
            .status(302);
        let user = f
            .repo
            .user_by_slug("invited-user")
            .await?
            .ok_or("missing invited user")?;
        assert_eq!(
            SettingsRepo::new(&f.repo).get_user(user.id, "language").await?,
            "de"
        );
        let invite = sent_link(&admin.mailbox, "Your OxShelf invitation").await?;
        let mut invited = Browser::new(&f, "/kb").await?;
        let form = invited.get(&invite).await?;
        form.status(200);
        let old = invited.id()?.to_owned();
        let accepted = invited
            .form(&invite, &form, None, &[("password", "invited-password")])
            .await?;
        accepted.status(302);
        assert_eq!(accepted.location()?, "/kb/login");
        assert_ne!(invited.id()?, old);
        assert!(!invited.storage.path().join(old).exists());
        invited.get(&invite).await?.status(302);
        assert!(
            f.repo
                .authenticate("invited@example.test", "invited-password")
                .await?
                .is_some()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn homepage_preferences_and_read_only_requests() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "/books").await?;
        browser.login("/books").await?;
        browser.get("/books/home").await?.status(200);
        let create = browser.get("/books/create-book").await?;
        browser
            .form("/books/books", &create, None, &[("name", "Mount Guide")])
            .await?
            .status(302);
        let book = "/books/books/mount-guide";
        browser.get(&format!("{book}?_method=DELETE")).await?.status(200);
        let sign_in = browser.id()?.to_owned();
        browser.get("/books/logout?_method=POST").await?.status(405);
        assert_eq!(sign_in, browser.id()?);
        let create = format!("{book}/create-page");
        let form = browser.get(&create).await?;
        form.status(200);
        browser
            .form(
                &create,
                &form,
                None,
                &[
                    ("name", "Landing Page"),
                    ("html", "<p>Custom home content</p>"),
                    ("editor", "wysiwyg2024"),
                ],
            )
            .await?
            .status(302);
        let id = entity_id(&f, "page", "landing-page").await?.to_string();
        let settings_path = "/books/settings/customization";
        for (ty, expected_component, needle) in [
            ("books", "Wiki/Library", "Mount Guide"),
            ("bookshelves", "Wiki/Library", "shelves"),
            ("page", "Wiki/PageShow", "Custom home content"),
            ("default", "Wiki/Home", "recently_updated"),
        ] {
            let form = browser.get(settings_path).await?;
            browser
                .form(
                    settings_path,
                    &form,
                    None,
                    &[("setting-app-homepage-type", ty), ("setting-app-homepage", &id)],
                )
                .await?
                .status(302);
            let page = browser.get("/books/home").await?;
            page.status(200);
            let inertia = crate::inertia_test::parse_page(&page.text).ok_or("expected Inertia home")?;
            assert_eq!(
                inertia["component"], expected_component,
                "wrong component on {ty}"
            );
            assert!(page.text.contains(needle), "missing {needle:?} on {ty}");
        }
        let profile = browser.get("/books/my-account/profile").await?;
        browser
            .form(
                "/books/my-account/profile",
                &profile,
                Some("PUT"),
                &[("name", "New Profile"), ("email", EMAIL)],
            )
            .await?
            .status(302);
        browser.get("/books/user/new-profile").await?.status(200);
        let interface = browser.get("/books/my-account/interface").await?;
        browser
            .form(
                "/books/my-account/interface",
                &interface,
                Some("PUT"),
                &[("language", "fr"), ("display_mode", "dark")],
            )
            .await?
            .status(302);
        let page = browser.get("/books/books").await?;
        assert!(page.text.contains("lang=\"fr-FR\""));
        let csrf = page.token()?;
        let mime = "application/x-www-form-urlencoded";
        for (path, body, expected) in [
            ("change-view/books", "view=list&_return=%2Fbooks%2Fbooks", 302),
            ("change-sort/books", "sort=updated_at&order=desc", 302),
            ("change-expansion/home-details", "expand=true", 204),
            ("toggle-dark-mode", "_return=%2Fbooks%2Fbooks", 302),
        ] {
            let response = browser
                .request(
                    Method::PATCH,
                    &format!("/books/preferences/{path}"),
                    Some((mime, body.into())),
                    Some(csrf),
                )
                .await?;
            response.status(expected);
            if path == "toggle-dark-mode" {
                assert_eq!(response.location()?, "/books/books");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reset_uses_stored_mailbox_and_does_not_wait_for_mail() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "/kb").await?;
        let admin = f.repo.user_context(1).await?;
        account(&f, &admin, "Cafe Reader", "cafe@example.test", &[3]).await?;
        browser.mailbox.pause.store(true, Ordering::Relaxed);
        let form = browser.get("/kb/password/email").await?;
        let known = tokio::time::timeout(
            Duration::from_secs(3),
            browser.form(
                "/kb/password/email",
                &form,
                None,
                &[("email", "CAFÉ@example.test")],
            ),
        )
        .await??;
        tokio::time::timeout(Duration::from_secs(3), browser.mailbox.started.notified()).await?;
        let unknown = browser
            .form(
                "/kb/password/email",
                &form,
                None,
                &[("email", "not-registered@example.test")],
            )
            .await?;
        assert_eq!(known.status, unknown.status);
        assert_eq!(known.location()?, unknown.location()?);
        assert_eq!(known.text, unknown.text);
        browser.mailbox.release.notify_one();
        let message = next_mail(&browser.mailbox).await?;
        assert_eq!(message.to.len(), 1);
        assert_eq!(message.to[0].address, "cafe@example.test");
        let link = url::Url::parse(&message.text_body)?;
        assert_eq!(
            link.query_pairs().collect::<Vec<_>>(),
            [("email".into(), "cafe@example.test".into())]
        );
        let reset = browser.get(&link[url::Position::BeforePath..]).await?;
        reset.status(200);
        let reset_props =
            crate::inertia_test::parse_props(&reset.text).ok_or("expected Inertia ResetPassword props")?;
        assert_eq!(reset_props["model"]["email"], "cafe@example.test");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sessions_follow_password_mfa_and_confirmation_state() -> Result {
    live(|f| async move {
        let mut first = Browser::new(&f, "").await?;
        let mut second = Browser::new(&f, "").await?;
        first.login("").await?;
        second.login("").await?;
        first.get("/books").await?.status(200);
        second.get("/books").await?.status(200);
        let form = first.get("/my-account/auth").await?;
        first
            .form(
                "/my-account/auth/password",
                &form,
                Some("PUT"),
                &[
                    ("password-current", PASSWORD),
                    ("password", "changed-password"),
                    ("password-confirm", "changed-password"),
                ],
            )
            .await?
            .status(302);
        first.get("/books").await?.status(200);
        assert_eq!(second.get("/books").await?.location()?, "/login");
        second.login_as("", EMAIL, "changed-password").await?;
        let admin = f.repo.user_context(1).await?;
        let roles = f.table("roles");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {roles} SET mfa_enforced=1 WHERE id=?"
        )))
        .bind(admin.role_ids()[0])
        .execute(&f.pool)
        .await?;
        assert_eq!(second.get("/books").await?.location()?, "/login");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {roles} SET mfa_enforced=0 WHERE id=?"
        )))
        .bind(admin.role_ids()[0])
        .execute(&f.pool)
        .await?;
        second.login_as("", EMAIL, "changed-password").await?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email_confirmed=0 WHERE id=1"
        )))
        .execute(&f.pool)
        .await?;
        SettingsRepo::new(&f.repo)
            .set("registration-confirmation", &serde_json::json!(true))
            .await?;
        assert_eq!(second.get("/books").await?.location()?, "/login");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn auth_throttles_and_rejects_excessive_forms_before_csrf() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        let encoded = "a=1&".repeat(1025);
        let response = browser
            .request(
                Method::POST,
                "/login",
                Some(("application/x-www-form-urlencoded", encoded)),
                None,
            )
            .await?;
        response.status(413);
        assert_eq!(std::fs::read_dir(browser.storage.path())?.count(), 0);
        let login = browser.get("/login").await?;
        for _ in 0..8 {
            browser
                .form(
                    "/login",
                    &login,
                    None,
                    &[("email", EMAIL), ("password", "not-the-password")],
                )
                .await?
                .status(302);
        }
        let variant = EMAIL.to_uppercase();
        browser
            .form(
                "/login",
                &login,
                None,
                &[("email", &variant), ("password", PASSWORD)],
            )
            .await?
            .status(429);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn account_management_preserves_roles_and_revokes_reset_tokens() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        let admin = f.repo.user_context(1).await?;
        let manager_role = role(&f, &admin, "User Manager", &[Permission::UsersManage]).await?;
        let manager = account(&f, &admin, "Manager", "manager@example.test", &[manager_role.id]).await?;
        let reader = account(&f, &admin, "Reader", "reader@example.test", &[3, 4]).await?;
        let mut second = Browser::new(&f, "").await?;
        second.login_as("", &reader.email, PASSWORD).await?;
        second.get("/my-account/auth").await?.status(200);
        browser.login_as("", &manager.email, PASSWORD).await?;
        let path = format!("/settings/users/{}", reader.id);
        let edit = browser.get(&path).await?;
        let invalid = browser
            .form(
                &path,
                &edit,
                Some("PUT"),
                &[
                    ("name", ""),
                    ("email", &reader.email),
                    ("roles[]", &manager_role.id.to_string()),
                ],
            )
            .await?;
        invalid.status(302);
        assert_eq!(invalid.location()?, path);
        let edit = browser.get(&path).await?;
        edit.status(200);
        let edit_props =
            crate::inertia_test::parse_props(&edit.text).ok_or("expected Inertia UserForm props")?;
        assert!(
            !edit_props["auth"]["permissions"]["user-roles-manage"]
                .as_bool()
                .unwrap_or(false),
            "user without user-roles-manage cannot edit roles"
        );
        for id in [3, 4] {
            assert!(
                edit_props["user"]["role_ids"]
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|v| v.as_u64() == Some(id))),
                "expected existing role {id} preserved on user"
            );
        }
        assert!(
            !edit_props["user"]["role_ids"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v.as_u64() == Some(u64::from(manager_role.id)))),
            "ungranted role must not appear on user"
        );
        let (_, reset) = f
            .repo
            .create_password_reset(&reader.email)
            .await?
            .ok_or("missing reset")?;
        browser
            .form(
                &path,
                &edit,
                Some("PUT"),
                &[
                    ("name", "Renamed Reader"),
                    ("email", &reader.email),
                    ("roles[0]", "0"),
                    ("password", "new-reader-password"),
                    ("password-confirm", "new-reader-password"),
                ],
            )
            .await?
            .status(302);
        let revoked = second.get("/my-account/auth").await?;
        revoked.status(302);
        assert_eq!(revoked.location()?, "/login");
        let target = f.repo.user_context(reader.id).await?;
        assert_eq!(target.user().name, "Renamed Reader");
        assert_eq!(target.role_ids(), [3, 4]);
        let manager = f.repo.user_context(manager.id).await?;
        assert!(matches!(
            f.repo
                .update_user(
                    &manager,
                    reader.id,
                    &UpdateUserInput {
                        name: "Renamed Reader",
                        email: &reader.email,
                        password: None,
                        roles: Some(Vec::new()),
                    }
                )
                .await,
            Err(oxshelf_core::DomainError::Forbidden)
        ));
        assert_eq!(f.repo.user_context(reader.id).await?.role_ids(), [3, 4]);
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        assert!(
            !f.repo
                .clone()
                .with_auth_options(&config)
                .consume_password_reset(&reader.email, &reset, "different-password")
                .await?
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn failed_invitation_can_be_resent_from_user_settings() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        browser.login("").await?;
        browser.mailbox.fail.store(true, Ordering::Relaxed);
        let create = browser.get("/settings/users/create").await?;
        let reply = browser
            .form(
                "/settings/users/create",
                &create,
                None,
                &[
                    ("name", "Pending Reader"),
                    ("email", "pending@example.test"),
                    ("send_invite", "true"),
                    ("language", "fr"),
                ],
            )
            .await?;
        reply.status(302);
        let edit = browser.get(reply.location()?).await?;
        assert!(edit.text.contains("Could not deliver the invitation"));
        let user = f
            .repo
            .user_by_slug("pending-reader")
            .await?
            .ok_or("missing pending user")?;
        assert_eq!(
            SettingsRepo::new(&f.repo).get_user(user.id, "language").await?,
            "fr"
        );
        let table = f.table("user_invites");
        let stored_digest = || async {
            sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
                "SELECT token FROM {table} WHERE user_id=?"
            )))
            .bind(user.id)
            .fetch_one(&f.pool)
            .await
        };
        let original = stored_digest().await?;
        let path = format!("/settings/users/{}/resend-invite", user.id);
        browser.mailbox.fail.store(false, Ordering::Relaxed);
        browser.form(&path, &edit, None, &[]).await?.status(302);
        assert_ne!(original, stored_digest().await?);
        let link = sent_link(&browser.mailbox, "Your OxShelf invitation").await?;
        let token = link.rsplit('/').next().ok_or("missing invite token")?;
        assert_eq!(
            f.repo.verify_account_token(AccountToken::Invite, token).await?,
            Some(user.id)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn admin_retries_keep_checkbox_selections_and_registration_none() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        browser.login("").await?;
        let admin = f.repo.user_context(1).await?;
        let old_role = role(&f, &admin, "Existing Grant", &[Permission::BookViewAll]).await?;
        let new_role = role(&f, &admin, "Submitted Grant", &[Permission::PageViewAll]).await?;
        let user = account(&f, &admin, "Reader", "retry@example.test", &[old_role.id]).await?;
        let path = format!("/settings/users/{}", user.id);
        let edit = browser.get(&path).await?;
        let old = format!("roles[{}]", old_role.id);
        let new = format!("roles[{}]", new_role.id);
        assert!(checkbox(&edit.text, &old)?);
        browser
            .form(
                &path,
                &edit,
                Some("PUT"),
                &[
                    ("name", ""),
                    ("email", &user.email),
                    (&new, &new_role.id.to_string()),
                ],
            )
            .await?
            .status(302);
        let retry = browser.get(&path).await?;
        assert!(!checkbox(&retry.text, &old)?);
        assert!(checkbox(&retry.text, &new)?);
        browser
            .form(
                &path,
                &retry,
                Some("PUT"),
                &[("name", ""), ("email", &user.email), ("roles[0]", "0")],
            )
            .await?
            .status(302);
        assert!(!checkbox(&browser.get(&path).await?.text, &old)?);

        let path = format!("/settings/roles/{}", old_role.id);
        let edit = browser.get(&path).await?;
        assert!(checkbox(&edit.text, "permissions[book-view-all]")?);
        browser
            .form(
                &path,
                &edit,
                Some("PUT"),
                &[("display_name", ""), ("permissions[page-view-all]", "true")],
            )
            .await?
            .status(302);
        let retry = browser.get(&path).await?;
        assert!(checkbox(&retry.text, "permissions[page-view-all]")?);
        assert!(!checkbox(&retry.text, "permissions[book-view-all]")?);
        browser
            .form(&path, &retry, Some("PUT"), &[("display_name", "")])
            .await?
            .status(302);
        assert!(!checkbox(
            &browser.get(&path).await?.text,
            "permissions[book-view-all]"
        )?);

        let settings = SettingsRepo::new(&f.repo);
        settings
            .set("registration-default-role", &serde_json::json!(old_role.id))
            .await?;
        let path = "/settings/registration";
        let form = browser.get(path).await?;
        browser
            .form(
                path,
                &form,
                None,
                &[
                    ("setting-registration-enabled", "true"),
                    ("setting-registration-role", "0"),
                ],
            )
            .await?
            .status(302);
        assert_eq!(settings.get_integer("registration-role", -1, 0, 1000).await?, 0);
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let registration = repo.register("No Role", "none@example.test", PASSWORD).await?;
        assert!(
            repo.user_context(registration.user.id)
                .await?
                .role_ids()
                .is_empty()
        );
        settings.remove("registration-role").await?;
        let registration = repo
            .register("Default Role", "default@example.test", PASSWORD)
            .await?;
        assert_eq!(
            repo.user_context(registration.user.id).await?.role_ids(),
            [old_role.id]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn shelf_editor_preserves_order_metadata_and_rolls_back_invalid_membership() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "/kb").await?;
        browser.login("/kb").await?;
        let admin = f.repo.user_context(1).await?;
        let make = |name| ContainerInput {
            name,
            ..Default::default()
        };
        let alpha = f.repo.create_book(&admin, &make("Alpha")).await?;
        let beta = f.repo.create_book(&admin, &make("Beta")).await?;
        let other = f.repo.create_book(&admin, &make("Unattached")).await?;
        let ordered = [beta.entity.key.id, alpha.entity.key.id];
        let shelf = f
            .repo
            .create_shelf_with_books(&admin, &make("Old Shelf"), &ordered)
            .await?;
        let data = f.table("entity_container_data");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {data} SET image_id=42,sort_rule_id=17,default_template_id=123 WHERE entity_id IN (?,?)"
        )))
        .bind(shelf.entity.key.id)
        .bind(alpha.entity.key.id)
        .execute(&f.pool)
        .await?;
        let edit = browser.get("/kb/shelves/old-shelf/edit").await?;
        edit.status(200);
        let edit_props =
            crate::inertia_test::parse_props(&edit.text).ok_or("expected Inertia ShelfForm props")?;
        let membership: String = edit_props["sorted_visible_shelf_books"]
            .as_array()
            .or_else(|| edit_props["shelf"]["visible_books"].as_array())
            .ok_or("missing shelf books prop")?
            .iter()
            .filter_map(|b| b["id"].as_u64().map(|id| id.to_string()))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(membership, format!("{},{}", ordered[0], ordered[1]));
        assert!(edit.text.contains(&other.entity.name));
        browser
            .form(
                "/kb/shelves/old-shelf",
                &edit,
                Some("PUT"),
                &[("name", "New Shelf"), ("books", &membership)],
            )
            .await?
            .status(302);
        let attached = f
            .repo
            .shelf_books(&admin, shelf.entity.key.id)
            .await?
            .iter()
            .map(|book| book.entity.key.id)
            .collect::<Vec<_>>();
        assert_eq!(attached, ordered);
        let edit = browser.get("/kb/shelves/new-shelf/edit").await?;
        browser
            .form(
                "/kb/shelves/new-shelf",
                &edit,
                Some("PUT"),
                &[("name", "Rolled Back"), ("books", "999999")],
            )
            .await?
            .status(404);
        let shelf = f.repo.shelf(shelf.entity.key.id).await?.ok_or("missing shelf")?;
        assert_eq!(shelf.entity.name, "New Shelf");
        assert_eq!(
            (
                shelf.data.image_id,
                shelf.data.sort_rule_id,
                shelf.data.default_template_id
            ),
            (Some(42), Some(17), Some(123))
        );
        assert_eq!(
            f.repo
                .shelf_books(&admin, shelf.entity.key.id)
                .await?
                .iter()
                .map(|book| book.entity.key.id)
                .collect::<Vec<_>>(),
            ordered
        );
        let edit = browser.get("/kb/books/alpha/edit").await?;
        browser
            .form(
                "/kb/books/alpha",
                &edit,
                Some("PUT"),
                &[("name", "Renamed Alpha")],
            )
            .await?
            .status(302);
        let saved = f.repo.book(alpha.entity.key.id).await?.ok_or("missing book")?;
        assert_eq!(
            (
                saved.data.image_id,
                saved.data.sort_rule_id,
                saved.data.default_template_id
            ),
            (Some(42), Some(17), Some(123))
        );

        let edit = browser.get("/kb/books/renamed-alpha/edit").await?;
        browser
            .form(
                "/kb/books/renamed-alpha",
                &edit,
                Some("PUT"),
                &[("name", "Renamed Alpha"), ("default_template_id", "")],
            )
            .await?
            .status(302);
        let template: Option<u64> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT default_template_id FROM {data} WHERE entity_id=? AND entity_type='book'"
        )))
        .bind(alpha.entity.key.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(template, None);

        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {data} SET default_template_id=123 WHERE entity_id=? AND entity_type='book'"
        )))
        .bind(alpha.entity.key.id)
        .execute(&f.pool)
        .await?;
        let edit = browser.get("/kb/books/renamed-alpha/edit").await?;
        browser
            .form(
                "/kb/books/renamed-alpha",
                &edit,
                Some("PUT"),
                &[("name", "Renamed Alpha"), ("default_template_id", "0")],
            )
            .await?
            .status(302);
        let template: Option<u64> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT default_template_id FROM {data} WHERE entity_id=? AND entity_type='book'"
        )))
        .bind(alpha.entity.key.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(template, None);

        let books = f
            .repo
            .visible_entities_page(&admin, EntityType::Book, (ListingSort::Name, false), 1, 1)
            .await?;
        assert_eq!(
            books
                .first()
                .ok_or("missing second alphabetical book")?
                .entity
                .name,
            "Renamed Alpha"
        );
        let books = f
            .repo
            .visible_entities_page(&admin, EntityType::Book, (ListingSort::Name, true), 1, 0)
            .await?;
        assert_eq!(
            books.first().ok_or("missing first descending book")?.entity.name,
            "Unattached"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn create_editor_is_read_only_until_post_and_drafts_use_parent_create() -> Result {
    live(|f| async move {
        let mut browser = Browser::new(&f, "").await?;
        let admin = f.repo.user_context(1).await?;
        let role = role(
            &f,
            &admin,
            "Authors Without Update",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageCreateAll,
            ],
        )
        .await?;
        let user = account(&f, &admin, "Create Only", "author@example.test", &[role.id]).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Guide",
                    ..Default::default()
                },
            )
            .await?;
        let chapter = f
            .repo
            .create_chapter(
                &admin,
                book.entity.key.id,
                &ContainerInput {
                    name: "Intro",
                    ..Default::default()
                },
            )
            .await?;
        browser.login_as("", &user.email, PASSWORD).await?;
        let table = f.table("entities");
        let count = || async {
            sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&f.pool)
                .await
        };
        let before = count().await?;
        for path in [
            "/books/guide/create-page",
            "/books/guide/chapter/intro/create-page",
        ] {
            let form = browser.get(path).await?;
            form.status(200);
            form.has_form(path, None);
            let form_page =
                crate::inertia_test::parse_page(&form.text).ok_or("expected Inertia PageCreate")?;
            assert_eq!(form_page["component"], "Wiki/PageCreate");
            assert_eq!(count().await?, before);
        }
        let path = "/books/guide/create-page";
        let form = browser.get(path).await?;
        browser
            .request(
                Method::POST,
                path,
                Some(("application/x-www-form-urlencoded", "name=Direct".into())),
                None,
            )
            .await?
            .status(419);
        let published = browser
            .form(
                path,
                &form,
                None,
                &[("name", "Direct"), ("html", "<p>published body</p>")],
            )
            .await?;
        assert_eq!(published.location()?, "/books/guide/page/direct");
        assert_eq!(count().await?, before + 1);
        assert!(
            browser
                .get(published.location()?)
                .await?
                .text
                .contains("published body")
        );
        // Save from the book editor and from the chapter editor, including Markdown.
        for (create, expected_chapter, field, content) in [
            (path, None, "html", "<p>initial HTML</p>"),
            (
                "/books/guide/chapter/intro/create-page",
                Some(chapter.entity.key.id),
                "markdown",
                "**initial Markdown**",
            ),
        ] {
            let count_before = count().await?;
            let form = browser.get(create).await?;
            form.status(200);
            let form_page =
                crate::inertia_test::parse_page(&form.text).ok_or("expected Inertia Wiki/PageCreate")?;
            assert_eq!(form_page["component"], "Wiki/PageCreate");
            assert_eq!(form_page["props"]["screen"]["action"], create);
            assert_eq!(count().await?, count_before);
            browser
                .request(
                    Method::POST,
                    create,
                    Some((
                        "application/x-www-form-urlencoded",
                        "name=Draft&save_draft=1".into(),
                    )),
                    None,
                )
                .await?
                .status(419);
            assert_eq!(count().await?, count_before);
            browser
                .form(create, &form, None, &[("name", ""), ("save_draft", "1")])
                .await?
                .status(422);
            assert_eq!(count().await?, count_before);
            let draft = browser
                .form(
                    create,
                    &form,
                    None,
                    &[("name", "Draft"), ("save_draft", "1"), (field, content)],
                )
                .await?;
            draft.status(302);
            let path = draft.location()?;
            let id: u64 = path
                .strip_prefix("/books/guide/draft/")
                .ok_or("missing draft redirect")?
                .parse()?;
            assert_eq!(count().await?, count_before + 1);
            let stored = f.repo.page(id).await?.ok_or("missing saved draft")?;
            assert!(stored.draft);
            assert_eq!(stored.entity.name, "Draft");
            assert_eq!(stored.entity.chapter_id.filter(|id| *id != 0), expected_chapter);
            if field == "markdown" {
                assert_eq!(stored.markdown, content);
                assert!(stored.html.contains("<strong>initial Markdown</strong>"));
            } else {
                assert!(stored.html.contains(content));
            }
            let edit = browser.get(path).await?;
            edit.status(200);
            let edit_page =
                crate::inertia_test::parse_page(&edit.text).ok_or("expected Inertia Wiki/PageEdit")?;
            assert_eq!(edit_page["component"], "Wiki/PageEdit");
            assert_eq!(edit_page["props"]["screen"]["id"], id);
            assert!(!edit.text.contains("name=\"save_draft\""));
            let autosave = format!("/ajax/page/{id}/save-draft");
            browser
                .request(
                    Method::PUT,
                    &autosave,
                    Some((
                        "application/json",
                        r#"{"name":"Autosaved","html":"<p>autosaved body</p>"}"#.into(),
                    )),
                    Some(edit.token()?),
                )
                .await?
                .status(200);
            let edit = browser.get(path).await?;
            assert!(edit.text.contains("Autosaved"));
            let result = browser.post_with_token(path, edit.token()?, None, &[]).await?;
            result.status(302);
            let shown = browser.get(result.location()?).await?;
            shown.status(200);
            assert!(shown.text.contains("autosaved body"));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hidden_parent_and_public_drafts_are_invisible_in_links_ajax_and_profiles() -> Result {
    live(|f| async move {
        let mut guest = Browser::new(&f, "").await?;
        let admin = f.repo.user_context(1).await?;
        let public = f.repo.public_user().await?;
        let public_role = *public.role_ids().first().ok_or("missing public role")?;
        SettingsRepo::new(&f.repo)
            .set("app-public", &serde_json::json!(true))
            .await?;
        let not_found = guest.get("/nonexistent-route").await?;
        not_found.status(404);
        assert!(!not_found.headers.contains_key(header::SET_COOKIE));
        assert_eq!(std::fs::read_dir(guest.storage.path())?.count(), 0);
        let make = |name| ContainerInput {
            name,
            ..Default::default()
        };
        let hidden = f.repo.create_book(&admin, &make("Secret Parent")).await?;
        let visible = f.repo.create_book(&admin, &make("Visible Guide")).await?;
        let page = f
            .repo
            .create_page(
                &admin,
                hidden.entity.key.id,
                None,
                &PageInput {
                    name: Some("Secret Descendant"),
                    ..Default::default()
                },
            )
            .await?;
        let visible_page = f
            .repo
            .create_page(
                &admin,
                visible.entity.key.id,
                None,
                &PageInput {
                    name: Some("Visible Article"),
                    ..Default::default()
                },
            )
            .await?;
        let draft = f
            .repo
            .create_draft_page(&admin, visible.entity.key.id, None)
            .await?;
        let permissions = PermissionsUpdater::new(&f.repo);
        permissions
            .update_entity_permissions(
                &admin,
                hidden.entity.key,
                &[EntityPermissionRule {
                    role_id: public_role,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        let allow = EntityPermissionRule {
            role_id: public_role,
            view: true,
            update: true,
            delete: true,
            ..Default::default()
        };
        permissions
            .update_entity_permissions(&admin, visible.entity.key, &[allow], None)
            .await?;
        permissions
            .update_entity_permissions(&admin, page.entity.key, &[allow], None)
            .await?;
        permissions
            .update_entity_permissions(&admin, visible_page.entity.key, &[allow], None)
            .await?;
        permissions
            .update_entity_permissions(&admin, draft.entity.key, &[allow], Some(public.id()))
            .await?;
        assert!(f.repo.visible_page(&public, page.entity.key.id).await?.is_some());
        assert!(f.repo.visible_page(&public, draft.entity.key.id).await?.is_none());
        let index = guest.get("/books/visible-guide").await?;
        index.status(200);
        let csrf = guest.get("/login").await?;
        for id in [page.entity.key.id, draft.entity.key.id] {
            let response = guest.get(&format!("/link/{id}")).await?;
            response.status(404);
            assert!(!response.headers.contains_key(header::LOCATION));
            for (method, tail) in [
                (Method::GET, ""),
                (Method::PUT, "/save-draft"),
                (Method::DELETE, ""),
            ] {
                let hidden = guest
                    .request(
                        method.clone(),
                        &format!("/ajax/page/{id}{tail}"),
                        None,
                        Some(csrf.token()?),
                    )
                    .await?;
                let missing = guest
                    .request(
                        method,
                        &format!("/ajax/page/999999{tail}"),
                        None,
                        Some(csrf.token()?),
                    )
                    .await?;
                hidden.status(404);
                missing.status(404);
                assert_eq!(hidden.text, missing.text);
            }
        }
        let profile = guest.get(&format!("/user/{}", admin.user().slug)).await?;
        profile.status(200);
        assert!(profile.text.contains("Visible Article"));
        assert!(profile.text.contains("page_create") || profile.text.contains("created page"));
        assert!(!profile.text.contains("Secret Descendant"));
        assert!(!profile.text.contains("Secret Parent"));
        assert!(!profile.text.contains(EMAIL));
        let (count, _) = f
            .repo
            .visible_profile_content(&public, admin.id(), EntityType::Page)
            .await?;
        assert_eq!(count, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revision_metadata_paginates_and_delete_requires_delete_grant() -> Result {
    live(|f| async move {
        let mut updating = Browser::new(&f, "").await?;
        let mut deleting = Browser::new(&f, "").await?;
        let admin = f.repo.user_context(1).await?;
        let updater_role = role(
            &f,
            &admin,
            "Revision Updater",
            &[
                Permission::BookViewAll,
                Permission::PageViewAll,
                Permission::RevisionViewAll,
                Permission::PageUpdateAll,
            ],
        )
        .await?;
        let deleter_role = role(
            &f,
            &admin,
            "Revision Deleter",
            &[
                Permission::BookViewAll,
                Permission::PageViewAll,
                Permission::RevisionViewAll,
                Permission::PageDeleteAll,
            ],
        )
        .await?;
        let updater = account(&f, &admin, "Updater", "updater@example.test", &[updater_role.id]).await?;
        let deleter = account(&f, &admin, "Deleter", "deleter@example.test", &[deleter_role.id]).await?;
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "History",
                    ..Default::default()
                },
            )
            .await?;
        let page = f
            .repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Revisions"),
                    html: Some("<p>First body</p>"),
                    summary: Some("First changelog"),
                    ..Default::default()
                },
            )
            .await?;
        let id = page.entity.key.id;
        for version in 2..=26 {
            let text = format!("Change number {version}");
            f.repo
                .update_page(
                    &admin,
                    id,
                    &PageInput {
                        summary: Some(&text),
                        html: Some(&text),
                        ..Default::default()
                    },
                )
                .await?;
        }
        let second = f.repo.list_revisions_meta(&admin, id, 25, 25).await?;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].revision_number, 1);
        let path = "/books/history/page/revisions/revisions";
        updating.login_as("", &updater.email, PASSWORD).await?;
        deleting.login_as("", &deleter.email, PASSWORD).await?;
        let first = deleting.get(path).await?;
        first.status(200);
        assert!(first.text.contains("page=2"));
        assert!(!first.text.contains("First changelog"));
        let next = format!("{path}?page=2");
        let up = updating.get(&next).await?;
        let down = deleting.get(&next).await?;
        assert!(down.text.contains("First changelog"));
        assert!(!down.text.contains("First body"));
        assert!(!down.text.contains("/changes"));
        let action = format!("{path}/{}/delete", second[0].id);
        assert!(!up.text.contains(&action));
        down.has_form(&action, Some("DELETE"));
        updating
            .request(Method::DELETE, &action, None, Some(up.token()?))
            .await?
            .status(403);
        deleting
            .form(&action, &down, Some("DELETE"), &[])
            .await?
            .status(302);
        assert!(f.repo.get_revision(&admin, id, second[0].id).await?.is_none());
        Ok(())
    })
    .await
}

/// Regression test for Finding #8: admin user create and update forms wire `external_auth_id`
/// end-to-end (create, edit, exact-byte duplicate rejection, blank rejection, deliberate clear,
/// and admin-guard enforcement).
#[tokio::test]
async fn admin_user_form_wires_external_auth_id_create_update_clear_and_uniqueness() -> Result {
    live(|f| async move {
        let mut admin = Browser::new(&f, "").await?;
        admin.login("").await?;

        // 1. Create user A with external_auth_id via POST /settings/users/create.
        let create_form = admin.get("/settings/users/create").await?;
        create_form.status(200);
        let created_a = admin
            .form(
                "/settings/users/create",
                &create_form,
                None,
                &[
                    ("name", "External Alpha"),
                    ("email", "alpha@example.test"),
                    ("external_auth_id", "sso-alpha"),
                    ("password", "alpha-password"),
                    ("password-confirm", "alpha-password"),
                    ("send_invite", "false"),
                ],
            )
            .await?;
        created_a.status(302);
        assert_eq!(created_a.location()?, "/settings/users");
        let user_a = f
            .repo
            .user_by_slug("external-alpha")
            .await?
            .ok_or("missing user A")?;
        assert_eq!(user_a.external_auth_id, "sso-alpha");

        // Edit page displays persisted external_auth_id.
        let path_a = format!("/settings/users/{}", user_a.id);
        let edit_a = admin.get(&path_a).await?;
        edit_a.status(200);
        let edit_a_props =
            crate::inertia_test::parse_props(&edit_a.text).ok_or("expected Inertia UserForm props")?;
        assert_eq!(
            edit_a_props["user"]["external_auth_id"], "sso-alpha",
            "edit form must render persisted external_auth_id"
        );

        // 2. Update user A's external_auth_id via PUT /settings/users/{id}.
        let updated_a = admin
            .form(
                &path_a,
                &edit_a,
                Some("PUT"),
                &[
                    ("name", "External Alpha"),
                    ("email", "alpha@example.test"),
                    ("external_auth_id", "sso-beta"),
                ],
            )
            .await?;
        updated_a.status(302);
        assert_eq!(updated_a.location()?, "/settings/users");
        let user_a = f.repo.user(user_a.id).await?.ok_or("missing user A")?;
        assert_eq!(user_a.external_auth_id, "sso-beta");

        // 3. Creating user B with duplicate external_auth_id fails with validation error back on form.
        let create_dup_form = admin.get("/settings/users/create").await?;
        let dup_create = admin
            .form(
                "/settings/users/create",
                &create_dup_form,
                None,
                &[
                    ("name", "External Beta"),
                    ("email", "beta@example.test"),
                    ("external_auth_id", "sso-beta"),
                    ("password", "beta-password"),
                    ("password-confirm", "beta-password"),
                    ("send_invite", "false"),
                ],
            )
            .await?;
        dup_create.status(302);
        assert_eq!(dup_create.location()?, "/settings/users/create");
        let dup_page = admin.get("/settings/users/create").await?;
        assert!(dup_page.text.contains("external_auth_id is already in use"));
        assert!(f.repo.user_by_slug("external-beta").await?.is_none());

        // 4. Trailing-space external_auth_id ("sso-beta ") is distinct from "sso-beta".
        let created_b = admin
            .form(
                "/settings/users/create",
                &dup_page,
                None,
                &[
                    ("name", "External Beta"),
                    ("email", "beta@example.test"),
                    ("external_auth_id", "sso-beta "),
                    ("password", "beta-password"),
                    ("password-confirm", "beta-password"),
                    ("send_invite", "false"),
                ],
            )
            .await?;
        created_b.status(302);
        assert_eq!(created_b.location()?, "/settings/users");
        let user_b = f
            .repo
            .user_by_slug("external-beta")
            .await?
            .ok_or("missing user B")?;
        assert_eq!(user_b.external_auth_id, "sso-beta ");

        // 5. Updating user B to duplicate "sso-beta" or whitespace-only "   " is rejected.
        let path_b = format!("/settings/users/{}", user_b.id);
        let edit_b = admin.get(&path_b).await?;
        let dup_update = admin
            .form(
                &path_b,
                &edit_b,
                Some("PUT"),
                &[
                    ("name", "External Beta"),
                    ("email", "beta@example.test"),
                    ("external_auth_id", "sso-beta"),
                ],
            )
            .await?;
        dup_update.status(302);
        assert_eq!(dup_update.location()?, path_b);
        let err_b = admin.get(&path_b).await?;
        assert!(err_b.text.contains("external_auth_id is already in use"));
        assert_eq!(
            f.repo
                .user(user_b.id)
                .await?
                .ok_or("missing user B")?
                .external_auth_id,
            "sso-beta "
        );

        let ws_update = admin
            .form(
                &path_b,
                &err_b,
                Some("PUT"),
                &[
                    ("name", "External Beta"),
                    ("email", "beta@example.test"),
                    ("external_auth_id", "   "),
                ],
            )
            .await?;
        ws_update.status(302);
        assert_eq!(ws_update.location()?, path_b);
        let ws_page = admin.get(&path_b).await?;
        assert!(ws_page.text.contains("external_auth_id cannot be blank"));

        // 6. Deliberately clearing user A's external_auth_id to "" removes the binding cleanly,
        //    freeing "sso-beta" to be assigned to user B.
        let edit_a2 = admin.get(&path_a).await?;
        let cleared_a = admin
            .form(
                &path_a,
                &edit_a2,
                Some("PUT"),
                &[
                    ("name", "External Alpha"),
                    ("email", "alpha@example.test"),
                    ("external_auth_id", ""),
                ],
            )
            .await?;
        cleared_a.status(302);
        assert_eq!(cleared_a.location()?, "/settings/users");
        assert_eq!(
            f.repo
                .user(user_a.id)
                .await?
                .ok_or("missing user A")?
                .external_auth_id,
            ""
        );

        let edit_b2 = admin.get(&path_b).await?;
        let reassigned_b = admin
            .form(
                &path_b,
                &edit_b2,
                Some("PUT"),
                &[
                    ("name", "External Beta"),
                    ("email", "beta@example.test"),
                    ("external_auth_id", "sso-beta"),
                ],
            )
            .await?;
        reassigned_b.status(302);
        assert_eq!(reassigned_b.location()?, "/settings/users");
        assert_eq!(
            f.repo
                .user(user_b.id)
                .await?
                .ok_or("missing user B")?
                .external_auth_id,
            "sso-beta"
        );

        // 7. Admin guard preserved: non-admin with users-manage cannot modify system admin's external_auth_id.
        let admin_ctx = f.repo.user_context(1).await?;
        let mgr_role = f
            .repo
            .create_role(
                &admin_ctx,
                &RoleInput {
                    name: "User Managers",
                    permissions: &[Permission::UsersManage],
                    ..Default::default()
                },
            )
            .await?;
        let mgr_user = f
            .repo
            .create_user(
                &admin_ctx,
                &oxshelf_core::users::UserInput {
                    name: "Manager One",
                    email: "mgr1@example.test",
                    password: Some(PASSWORD),
                    role_ids: &[mgr_role.id],
                },
            )
            .await?;
        let _ = mgr_user;
        let mut manager = Browser::new(&f, "").await?;
        manager.login_as("", "mgr1@example.test", PASSWORD).await?;
        let mgr_edit = manager.get("/settings/users/1").await?;
        let forbidden = manager
            .form(
                "/settings/users/1",
                &mgr_edit,
                Some("PUT"),
                &[
                    ("name", "Admin"),
                    ("email", EMAIL),
                    ("external_auth_id", "hijacked-admin-id"),
                ],
            )
            .await?;
        forbidden.status(403);
        assert_eq!(f.repo.user(1).await?.ok_or("missing admin")?.external_auth_id, "");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sqlite_boot_serves_persisted_content() -> Result {
    let storage = tempfile::tempdir()?;
    let database = storage.path().join("wiki.sqlite");
    let config = OxShelfConfig::from_pairs([
        ("APP_URL", "https://wiki.example.test"),
        ("DB_CONNECTION", "sqlite"),
        (
            "DB_DATABASE",
            database.to_str().ok_or("SQLite path is not UTF-8")?,
        ),
        ("CACHE_DRIVER", "array"),
        ("MAIL_DRIVER", "array"),
    ])?;
    let (repo, baseline) = oxshelf::boot_database(&config).await?;
    assert_eq!(baseline, oxshelf_core::schema::Baseline::Installed);
    let admin = repo.user_context(1).await?;
    repo.create_book(
        &admin,
        &ContainerInput {
            name: "SQLite field guide",
            ..Default::default()
        },
    )
    .await?;
    SettingsRepo::new(&repo)
        .set("app-public", &serde_json::json!(true))
        .await?;
    drop(repo);

    let (repo, baseline) = oxshelf::boot_database(&config).await?;
    assert_eq!(baseline, oxshelf_core::schema::Baseline::Existing);
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
    services.sessions = Box::new(FileSessions::new(
        storage.path().join("sessions"),
        Duration::from_secs(3600),
    ));
    let router = web_router(WebApp::new(config, repo, services, root)?);
    let response = router
        .oneshot(
            Request::builder()
                .uri("/books/sqlite-field-guide")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let html = String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await?.to_vec())?;
    assert!(html.contains("SQLite field guide"));
    Ok(())
}
