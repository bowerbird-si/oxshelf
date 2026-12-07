//! Exercises locale negotiation, theme resources, and layout storage against live MariaDB.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{config::OxShelfConfig, settings::SettingsRepo};
use serde_json::json;
use std::{fs, path::Path, time::Duration};
use tower::ServiceExt;

const SOURCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const GUEST: &str = "cccccccccccccccccccccccccccccccccccccccc";
const MANIFEST: &str = r#"{"name":"Fixture","description":"","version":"1.0.0"}"#;

fn copy(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        if item.file_type()?.is_dir() {
            copy(&item.path(), &target.join(item.file_name()))?;
        } else if item.file_type()?.is_file() {
            fs::copy(item.path(), target.join(item.file_name()))?;
        }
    }
    Ok(())
}

fn write(root: &Path, name: &str, content: &str) -> Result {
    let path = root.join(name);
    fs::create_dir_all(path.parent().ok_or("missing fixture parent")?)?;
    fs::write(path, content)?;
    Ok(())
}

struct Harness {
    router: Router,
    cookie: String,
    _tmp: tempfile::TempDir,
}

impl Harness {
    async fn new(fixture: &Fixture, automatic: bool) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        for path in ["lang", "resources/views", "resources/icons"] {
            copy(&Path::new(SOURCE).join(path), &root.join(path))?;
        }
        let theme = root.join("themes/test");
        for (dir, marker) in [("a-first", "module-first"), ("z-last", "module-last")] {
            let module = theme.join("modules").join(dir);
            write(&module, "bookstack-module.json", MANIFEST)?;
            write(&module, "views/marker.blade.html", marker)?;
            write(&module, "public/module.js", marker)?;
            write(&module, "public/style.css", marker)?;
            write(
                &module,
                "lang/fr/editor.json",
                &json!({"redo":marker,"undo":marker}).to_string(),
            )?;
            write(
                &module,
                "head/part.html",
                &format!("<script>/*{marker}-script*/</script><style>/*{marker}-style*/</style>"),
            )?;
        }
        write(&theme, "modules/no-manifest/public/skipped.js", "skipped")?;
        write(&theme, "lang/fr/editor.json", r#"{"undo":"theme-undo"}"#)?;
        write(&theme, "public/style.css", "/* from-theme */")?;
        write(
            &theme,
            "public/image.svg",
            "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        )?;
        write(&theme, "public/document.html", "<script>ignored as HTML</script>")?;
        write(root, "public/base-only.js", "not a theme asset")?;
        write(
            &theme,
            "oxshelf-theme.json",
            r#"{"render_before":[{"target_view":"marker","local_view":"custom-before"}],"render_after":[{"target_view":"marker","local_view":"custom-after"}]}"#,
        )?;
        write(&theme, "custom-before.blade.html", "before-include")?;
        write(&theme, "custom-after.blade.html", "after-include")?;
        write(
            &theme,
            "users/account/interface.blade.html",
            r#"@extends('layouts.simple')
@section('body')
@include('form.editor-translations')
@stop"#,
        )?;
        write(&theme, "views/auth/login.blade.html", "compat-loses")?;
        write(
            &theme,
            "auth/login.blade.html",
            r#"@extends('layouts.simple')
@section('body')
theme-auth
<div id="resource-marker">@include('marker')</div>
@include('form.editor-translations')
@stop"#,
        )?;
        write(
            &theme,
            "home/parts/default-card-recently-updated-pages.blade.html",
            "layout-block-visible",
        )?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("public/base-only.js"), theme.join("public/escape.js"))?;
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://example.test/wiki"),
            ("APP_LANG", "en"),
            ("APP_AUTO_LANG_PUBLIC", if automatic { "true" } else { "false" }),
            ("APP_THEME", "test"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
        ])?;
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let store = FileSessions::new(root.join("sessions"), Duration::from_secs(3600));
        if fixture.repo.session_user(1).await?.is_none() {
            let users = fixture.table("users");
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {users} SET password=? WHERE id=1"
            )))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&fixture.pool)
            .await?;
        }
        let admin = fixture
            .repo
            .session_user(1)
            .await?
            .ok_or("missing session user")?;
        for (id, actor, fingerprint) in [
            (MEMBER, Some(1), admin.session_fingerprint(CSRF.as_bytes())),
            (GUEST, None, None),
        ] {
            store.write(
                id,
                &serde_json::to_vec(&json!({"csrf": CSRF, "user_id": actor, "fingerprint":fingerprint,"flash":{},"old":{},"errors":{}}))?,
            )?;
        }
        services.sessions = Box::new(store);
        let cookie = config.session_cookie_name().to_owned();
        let router = web_router(WebApp::new(config, fixture.repo.clone(), services, root)?);
        Ok(Self {
            router,
            cookie,
            _tmp: tmp,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        session: Option<&str>,
        language: &str,
        form: &[(&str, &str)],
        csrf: bool,
    ) -> Result<Response<Body>> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().copied())
            .finish();
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/wiki{path}"))
            .header(header::ACCEPT_LANGUAGE, language)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(session) = session {
            req = req.header(header::COOKIE, format!("{}={session}", self.cookie));
        }
        if csrf {
            req = req.header("x-csrf-token", CSRF);
        }
        Ok(self.router.clone().oneshot(req.body(Body::from(body))?).await?)
    }

    async fn get(&self, path: &str, session: Option<&str>, language: &str) -> Result<Response<Body>> {
        self.send(Method::GET, path, session, language, &[], false).await
    }
}

async fn markup(response: Response<Body>) -> Result<String> {
    let status = response.status();
    let html = String::from_utf8(to_bytes(response.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
    assert_eq!(status, StatusCode::OK, "{html}");
    Ok(html)
}

fn editor_translations(html: &str) -> Result<serde_json::Value> {
    let json = html
        .split_once("window.editor_translations = ")
        .and_then(|(_, script)| script.split_once(";\n"))
        .map(|(json, _)| json)
        .ok_or("missing editor translations")?;
    Ok(serde_json::from_str(json)?)
}

#[tokio::test]
async fn guest_negotiation_and_member_preference_localize_html_and_editor() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        for (header, lang, direction, phrase) in [
            ("fr-FR", "en-GB", "ltr", "Save"),
            ("fr-FR, fr;q=0.8", "fr-FR", "ltr", "Sauvegarder"),
            ("ar", "ar", "rtl", "حفظ"),
        ] {
            let html = markup(h.get("/login", None, header).await?).await?;
            assert!(html.contains(&format!("lang=\"{lang}\"")), "{header}");
            assert!(html.contains(&format!("dir=\"{direction}\"")), "{header}");
            assert_eq!(editor_translations(&html)?["Save"], phrase, "{header}");
        }
        let disabled = Harness::new(&f, false).await?;
        assert!(
            markup(disabled.get("/login", None, "ar").await?)
                .await?
                .contains("lang=\"en-GB\"")
        );
        SettingsRepo::new(&f.repo).set_user(1, "language", "fr").await?;
        let html = markup(h.get("/my-account/interface", Some(MEMBER), "ar").await?).await?;
        assert!(html.contains("lang=\"fr-FR\""));
        let editor = editor_translations(&html)?;
        assert_eq!(editor["Save"], "Sauvegarder");
        assert_eq!(editor["Undo"], "theme-undo");
        assert_eq!(editor["Redo"], "module-last");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn theme_precedence_assets_and_head_nonces() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        SettingsRepo::new(&f.repo)
            .set(
                "app-custom-head",
                &json!("<script nonce='old'>/*custom-js*/</script><style>/*custom-css*/</style>"),
            )
            .await?;
        let resp = h.get("/login", None, "en").await?;
        let nonce = resp.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()?
            .split("'nonce-")
            .nth(1)
            .and_then(|part| part.split('\'').next())
            .ok_or("missing CSP nonce")?
            .to_owned();
        let html = markup(resp).await?;
        assert!(html.contains("theme-auth") && !html.contains("compat-loses"));
        let marker = html
            .split_once("<div id=\"resource-marker\">")
            .and_then(|(_, tail)| tail.split_once("</div>"))
            .map(|(marker, _)| marker)
            .ok_or("missing theme marker")?;
        assert!(
            marker.starts_with("before-include") && marker.ends_with("after-include"),
            "{marker}"
        );
        assert!(
            marker.contains("module-last") && !marker.contains("module-first"),
            "{marker}"
        );
        for (tag, content) in [
            ("script", "custom-js"),
            ("style", "custom-css"),
            ("script", "module-first-script"),
            ("style", "module-first-style"),
            ("script", "module-last-script"),
            ("style", "module-last-style"),
        ] {
            assert!(html.contains(&format!("<{tag} nonce=\"{nonce}\">/*{content}*/")));
        }
        assert!(html.find("custom-css") < html.find("module-first-script"));
        assert!(html.find("module-first-style") < html.find("module-last-script"));
        for (path, mime, body) in [
            ("style.css", "text/css", "/* from-theme */"),
            ("module.js", "text/javascript", "module-first"),
            ("image.svg", "image/svg+xml", "<svg"),
            ("document.html", "text/plain", "<script>"),
        ] {
            let resp = h.get(&format!("/theme/test/{path}"), None, "").await?;
            assert_eq!(resp.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(resp.headers()[header::CACHE_CONTROL], "public, max-age=86400");
            assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
            assert!(markup(resp).await?.starts_with(body));
        }
        for path in [
            "/theme/other/style.css",
            "/theme/test/missing.js",
            "/theme/test/%2e%2e/style.css",
            "/theme/test/escape.js",
            "/theme/test/base-only.js",
            "/theme/test/skipped.js",
            "/theme/test/public%2fstyle.css",
        ] {
            assert_eq!(
                h.get(path, None, "").await?.status(),
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn member_layout_editor_moves_and_resets_blocks_with_csrf() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        let settings = SettingsRepo::new(&f.repo);
        settings.set("app-public", &json!(true)).await?;
        let path = "/layouts/home-default";
        assert_eq!(h.get(path, None, "").await?.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            h.send(Method::PUT, path, Some(GUEST), "", &[], true)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            h.send(Method::PUT, path, Some(MEMBER), "", &[], false)
                .await?
                .status()
                .as_u16(),
            419
        );
        for location in [
            "home-non-default",
            "shelves-index",
            "shelves-show",
            "books-index",
            "books-show",
            "chapters-show",
            "pages-show",
        ] {
            let editor = markup(h.get(&format!("/layouts/{location}"), Some(MEMBER), "").await?).await?;
            assert!(
                editor.contains("layout-reset-form") && editor.contains("data-block-id="),
                "{location}"
            );
        }
        for index in ["/books", "/shelves"] {
            assert!(
                markup(h.get(index, Some(MEMBER), "").await?)
                    .await?
                    .contains("class=\"actions"),
                "{index}"
            );
        }
        let editor = markup(h.get(path, Some(MEMBER), "").await?).await?;
        let block = "builtin_home-recently-updated-pages";
        assert!(
            editor.contains("component=\"layout-editor\"")
                && editor.contains(&format!("data-block-id=\"{block}\""))
        );
        assert!(
            markup(h.get("/", Some(MEMBER), "").await?)
                .await?
                .contains("layout-block-visible")
        );
        let layout = json!({"unused":[block,"unknown"]}).to_string();
        let resp = h
            .send(Method::PUT, path, Some(MEMBER), "", &[("layout", &layout)], true)
            .await?;
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(resp.headers()[header::LOCATION], "/wiki/layouts/home-default");
        assert!(
            markup(h.get(path, Some(MEMBER), "").await?)
                .await?
                .contains("Layout preferences have been updated")
        );
        let table = f.table("settings");
        let value_type: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT type FROM {table} WHERE setting_key=?"
        )))
        .bind("user:1:view-layout#home-default")
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(value_type, "string");
        let value = settings.get_user(1, "view-layout#home-default").await?;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(value.as_str().ok_or("layout not stored")?)?,
            json!({"unused":[block]})
        );
        assert!(
            !markup(h.get("/", Some(MEMBER), "").await?)
                .await?
                .contains("layout-block-visible")
        );
        assert_eq!(
            h.send(Method::PUT, &format!("{path}/reset"), Some(MEMBER), "", &[], true)
                .await?
                .status(),
            StatusCode::FOUND
        );
        assert!(
            !settings
                .list(Some(1))
                .await?
                .iter()
                .any(|row| row.setting_key == "user:1:view-layout#home-default")
        );
        assert!(
            markup(h.get("/", Some(MEMBER), "").await?)
                .await?
                .contains("layout-block-visible")
        );
        Ok(())
    })
    .await
}
