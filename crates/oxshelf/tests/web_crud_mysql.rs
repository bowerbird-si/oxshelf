//! Browser-equivalent HTTP workflows on an isolated MySQL-family namespace.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::FileSessions;
use oxshelf_core::{config::OxShelfConfig, trash::TrashCan};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailTransport, SendFuture};
use sqlx::AssertSqlSafe;
use std::{path::Path, sync::Arc, time::Duration};
use tower::ServiceExt;

const EMAIL: &str = "admin@example.invalid";
const PASSWORD: &str = "testing-password";

struct Browser {
    router: Router,
    cookie: Option<String>,
    storage: tempfile::TempDir,
    mailbox: Arc<ArrayTransport>,
}

struct TestMail(Arc<ArrayTransport>);

impl MailTransport for TestMail {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        self.0.send(message)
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
        let marker = "name=\"_token\" value=\"";
        let token = self
            .text
            .split_once(marker)
            .and_then(|(_, tail)| tail.split_once('"'))
            .map(|(token, _)| token)
            .ok_or("missing CSRF input")?;
        assert_eq!(token.len(), 40);
        assert!(token.bytes().all(|b| b.is_ascii_alphanumeric()));
        Ok(token)
    }

    fn has_form(&self, path: &str, verb: Option<&str>) {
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
        let mailbox = Arc::new(ArrayTransport::default());
        services.mail = Box::new(TestMail(mailbox.clone()));
        let table = fixture.table("users");
        let hash = bcrypt_fixture()?;
        assert!(hash.starts_with("$2y$"));
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {table} SET email=?,password=?,email_confirmed=1 WHERE id=1"
        )))
        .bind(EMAIL)
        .bind(hash)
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
        let mut fields = fields.to_vec();
        fields.push(("_token", page.token()?));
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
        let login = format!("{mount}/login");
        let page = self.get(&login).await?;
        page.status(200);
        let response = self
            .form(&login, &page, None, &[("email", EMAIL), ("password", PASSWORD)])
            .await?;
        response.status(302);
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
        assert!(login.text.contains("/kb/dist/app.js?version="));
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
        assert!(csp.contains("'strict-dynamic' 'self'"));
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
            let js = browser.get(&format!("{mount}/dist/app.js")).await?;
            js.status(200);
            assert_eq!(js.headers[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
            let css = browser
                .get(&format!("{mount}/dist/styles.css?version=v26.09.3"))
                .await?;
            css.status(200);
            assert_eq!(css.headers[header::CONTENT_TYPE], "text/css; charset=utf-8");
            assert!(css.headers[header::CACHE_CONTROL].to_str()?.contains("immutable"));
            for traversal in ["/dist/../icon.png", "/dist/%2e%2e/icon.png", "/dist/%2Fapp.js"] {
                browser.get(&format!("{mount}{traversal}")).await?.status(404);
            }
            if !mount.is_empty() {
                browser.get("/status").await?.status(404);
                browser.get("/dist/app.js").await?.status(404);
            }
            browser.login(mount).await?;
            let books = browser.get(&format!("{mount}/books")).await?;
            books.status(200);
            assert!(books.text.contains(&format!("href=\"{mount}/create-book\"")));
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
        let draft = browser.get(&format!("{chapter_path}/create-page")).await?;
        draft.status(302);
        let draft_path = draft.location()?;
        let id = draft_path.rsplit('/').next().ok_or("missing draft ID")?;
        let edit = browser.get(draft_path).await?;
        edit.status(200);
        let save = browser.request(Method::PUT,&format!("/kb/ajax/page/{id}/save-draft"),Some(("application/json",serde_json::json!({"name":"Start","html":"<p>autosave content</p>"}).to_string())),Some(edit.token()?)).await?;
        save.status(200);
        assert!(save.text.contains("\"status\":\"success\""));
        let draft_json = browser.get(&format!("/kb/ajax/page/{id}")).await?;
        assert!(draft_json.text.contains("autosave content"));
        let page = browser.form(draft_path,&edit,None,&[("name","Start"),("html","<p>first version</p><script>window.injected=true</script>")]).await?;
        page.status(302);
        let page_path = page.location()?;
        let shown = browser.get(page_path).await?;
        shown.status(200);
        assert!(shown.text.contains("first version"));
        assert!(!shown.text.contains("window.injected"));
        assert!(shown.text.contains("book-tree"));
        let edit = browser.get(&format!("{page_path}/edit")).await?;
        edit.status(200);
        let page = browser.form(page_path,&edit,Some("PUT"),&[("name","New Start"),("html","<p>second version</p>"),("summary","Build the next version")]).await?;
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
        let revisions = f.repo.list_revisions(&admin,id.parse()?).await?;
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
        assert!(f.repo.page(id.parse()?).await?.is_none());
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
        let draft = browser.get("/books/old-guide/create-page").await?;
        let path = draft.location()?;
        let id = path.rsplit('/').next().ok_or("missing ID")?;
        let form = browser.get(path).await?;
        browser
            .form(path, &form, None, &[("name", "Wiki Page")])
            .await?
            .status(302);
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

fn sent_link(mailbox: &ArrayTransport, subject: &str) -> Result<String> {
    let messages = mailbox.take()?;
    assert_eq!(messages.len(), 1);
    let message = messages.first().ok_or("missing mail")?;
    assert_eq!(message.subject, subject);
    let link = url::Url::parse(&message.text_body)?;
    assert_eq!(link.origin().ascii_serialization(), "https://wiki.example.test");
    Ok(link[url::Position::BeforePath..].to_owned())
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
        let obsolete = sent_link(&member.mailbox, "Confirm your OxShelf account")?;
        let form = member.get("/kb/register/confirm/awaiting").await?;
        form.status(200);
        member
            .form("/kb/register/confirm/resend", &form, None, &[])
            .await?
            .status(302);
        let confirmation = sent_link(&member.mailbox, "Confirm your OxShelf account")?;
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
        let reset = sent_link(&member.mailbox, "Reset your OxShelf password")?;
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
                    ("roles[]", &role.id.to_string()),
                ],
            )
            .await?
            .status(302);
        let invite = sent_link(&admin.mailbox, "Your OxShelf invitation")?;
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
        let created = browser.get(&format!("{book}/create-page")).await?;
        let draft = created.location()?;
        let id = draft.rsplit('/').next().ok_or("no page ID")?;
        let form = browser.get(draft).await?;
        browser
            .form(
                draft,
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
        let settings_path = "/books/settings/customization";
        for (ty, needle) in [
            ("books", "Mount Guide"),
            ("bookshelves", "Shelves"),
            ("page", "Custom home content"),
            ("default", "Recently Updated Pages"),
        ] {
            let form = browser.get(settings_path).await?;
            browser
                .form(
                    settings_path,
                    &form,
                    None,
                    &[("setting-app-homepage-type", ty), ("setting-app-homepage", id)],
                )
                .await?
                .status(302);
            let page = browser.get("/books/home").await?;
            page.status(200);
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
