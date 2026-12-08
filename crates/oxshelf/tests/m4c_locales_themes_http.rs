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
use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContainerInput,
    permissions::{EntityPermissionRule, PermissionsUpdater},
    revisions::PageInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::json;
use sqlx::AssertSqlSafe;
use std::{fs, path::Path, time::Duration};
use tower::ServiceExt;

const SOURCE: &str = env!("CARGO_MANIFEST_DIR");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const READER: &str = "dddddddddddddddddddddddddddddddddddddddd";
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
    temp: tempfile::TempDir,
}

impl Harness {
    async fn new(fixture: &Fixture, automatic: bool) -> Result<Self> {
        Self::configured(fixture, automatic, false, false).await
    }

    async fn configured(
        fixture: &Fixture,
        automatic: bool,
        restricted: bool,
        override_labels: bool,
    ) -> Result<Self> {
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
        write(
            &theme,
            "modules/z-last/oxshelf-theme.json",
            r#"{"view_blocks":[{"id":"module-block","location":"home-default","default_position":"right","label":"A module block","template":"module-block"}]}"#,
        )?;
        write(
            &theme,
            "modules/z-last/views/module-block.blade.html",
            "module-block-{{ position }}",
        )?;
        write(&theme, "modules/no-manifest/public/skipped.js", "skipped")?;
        write(&theme, "lang/fr/editor.json", r#"{"undo":"theme-undo"}"#)?;
        if override_labels {
            write(
                &theme,
                "lang/fr/settings.json",
                r#"{"language_select":{"en":"Anglais du thème"}}"#,
            )?;
        }
        write(
            &theme,
            "modules/a-first/lang/fr/settings.json",
            r#"{"language_select":{"fr":"Français du module"}}"#,
        )?;
        write(&theme, "public/logo@2x.png", "retina")?;
        write(&theme, "public/my logo.png", "space")?;
        write(&theme, "public/extra+logo.png", "plus")?;
        write(&theme, "settings/categories/beans.blade.html", "beans-view")?;
        write(
            &theme,
            "custom-block.blade.html",
            "<p>theme-block-{{ position }}</p>",
        )?;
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
            r#"{"render_before":[{"target_view":"marker","local_view":"custom-before"}],"render_after":[{"target_view":"marker","local_view":"custom-after"}],"view_blocks":[{"id":"theme-block","location":"home-default","default_position":"left","label":"A theme block","template":"custom-block"}]}"#,
        )?;
        write(&theme, "custom-before.blade.html", "before-include")?;
        write(&theme, "custom-after.blade.html", "after-include")?;
        write(
            &theme,
            "users/account/interface.blade.html",
            r#"@extends('layouts.simple')
@section('body')
@include('form.editor-translations')
@include('users.parts.language-option-row', {value: locale.app_locale})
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
            "layout-block-visible @foreach(page in recently_updated_pages) mounted-{{ page.name }} @endforeach",
        )?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("public/base-only.js"), theme.join("public/escape.js"))?;
        let mut settings = vec![
            ("APP_URL", "https://example.test/wiki"),
            ("APP_LANG", "en"),
            ("APP_AUTO_LANG_PUBLIC", if automatic { "true" } else { "false" }),
            ("APP_THEME", "test"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
        ];
        if restricted {
            settings.extend([
                ("ALLOWED_STYLE_SOURCES", "https://styles.example.test"),
                ("ALLOWED_IMAGE_SOURCES", "* data:"),
                ("ALLOWED_DEFAULT_SOURCES", "'self' https://assets.example.test"),
                ("ALLOWED_IFRAME_HOSTS", "https://portal.example.test"),
                ("ALLOWED_IFRAME_SOURCES", "https://player.example.test forbidden;"),
                ("DRAWIO", "false"),
            ]);
        }
        let config = OxShelfConfig::from_pairs(settings)?;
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
                &serde_json::to_vec(&json!({"csrf": CSRF, "user_id": actor, "fingerprint":fingerprint,"flash":{},"old":{},"errors":{},"preferences": if id == GUEST { json!({"language":"ja"}) } else { json!({}) }}))?,
            )?;
        }
        services.sessions = Box::new(store);
        let cookie = config.session_cookie_name().to_owned();
        let router = web_router(WebApp::new(config, fixture.repo.clone(), services, root)?);
        Ok(Self {
            router,
            cookie,
            temp: tmp,
        })
    }

    async fn add_reader(&self, fixture: &Fixture) -> Result {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = fixture.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let user = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Fixture reader",
                    email: "fixture-reader@example.test",
                    password: Some("fixture reader password"),
                    role_ids: &[3],
                },
            )
            .await?;
        let actor = repo
            .session_user(user.id)
            .await?
            .ok_or("missing reader session user")?;
        let sessions = FileSessions::new(self.temp.path().join("sessions"), Duration::from_secs(3600));
        sessions.write(READER,&serde_json::to_vec(&json!({
            "csrf":CSRF,"user_id":user.id,"fingerprint":actor.session_fingerprint(CSRF.as_bytes()),"flash":{},"old":{},"errors":{},
        }))?)?;
        Ok(())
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
        assert!(
            markup(disabled.get("/login", Some(GUEST), "ar").await?)
                .await?
                .contains("lang=\"ja\"")
        );
        assert!(
            markup(h.get("/login", Some(GUEST), "ar").await?)
                .await?
                .contains("lang=\"ar\"")
        );
        SettingsRepo::new(&f.repo).set_user(1, "language", "fr").await?;
        let html = markup(h.get("/my-account/interface", Some(MEMBER), "ar").await?).await?;
        assert!(html.contains("lang=\"fr-FR\""));
        let editor = editor_translations(&html)?;
        assert_eq!(editor["Save"], "Sauvegarder");
        assert_eq!(editor["Undo"], "theme-undo");
        assert_eq!(editor["Redo"], "module-last");
        assert!(html.contains("value=\"en\">Anglais</option>") && html.contains("Français du module"));
        let overridden = Harness::configured(&f, true, false, true).await?;
        assert!(
            markup(overridden.get("/my-account/interface", Some(MEMBER), "").await?)
                .await?
                .contains("value=\"en\">Anglais du thème</option>")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn theme_precedence_assets_and_head_nonces() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        let settings = SettingsRepo::new(&f.repo);
        settings.set("app-public", &json!(true)).await?;
        let head = "<script nonce='old'>/*custom-js*/</script><style>/*custom-css*/</style>";
        assert_eq!(
            h.send(
                Method::POST,
                "/settings/customization",
                Some(MEMBER),
                "",
                &[("setting-app-custom-head", head)],
                true
            )
            .await?
            .status(),
            StatusCode::FOUND
        );
        assert_eq!(settings.get("app-custom-head").await?, json!(head));
        assert!(
            markup(h.get("/", None, "").await?)
                .await?
                .contains("/*custom-js*/")
        );
        assert!(
            !markup(h.get("/settings/features", Some(MEMBER), "").await?)
                .await?
                .contains("/*custom-js*/")
        );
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
            ("logo@2x.png", "image/png", "retina"),
            ("my%20logo.png", "image/png", "space"),
            ("extra+logo.png", "image/png", "plus"),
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
        assert_eq!(
            h.send(
                Method::POST,
                "/settings/customization",
                Some(MEMBER),
                "",
                &[("setting-app-custom-head", "")],
                true
            )
            .await?
            .status(),
            StatusCode::FOUND
        );
        assert!(
            settings
                .get("app-custom-head")
                .await?
                .as_str()
                .unwrap_or_default()
                .is_empty()
        );
        for path in ["/login", "/"] {
            let html = markup(h.get(path, None, "").await?).await?;
            assert!(!html.contains("/*custom-js*/"));
            assert!(html.contains("/*module-first-script*/"));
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

#[tokio::test]
async fn csp_sources_and_settings_categories() -> Result {
    live(|f| async move {
        let default = Harness::new(&f, true).await?;
        let response = default.get("/login", None, "").await?;
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY].to_str()?;
        assert!(policy.contains("style-src 'self' 'unsafe-inline' http: https:"));
        assert!(policy.contains("img-src 'self' data: blob: http: https:"));
        assert!(policy.contains("frame-ancestors 'self'"));
        assert!(!policy.contains("default-src"));
        let h = Harness::configured(&f, true, true, false).await?;
        let mut last_nonce = String::new();
        for _ in 0..2 {
            let response = h.get("/login", None, "").await?;
            let policy = response.headers()[header::CONTENT_SECURITY_POLICY].to_str()?;
            let nonce = policy
                .split("'nonce-")
                .nth(1)
                .and_then(|part| part.split('\'').next())
                .ok_or("missing nonce")?
                .to_owned();
            assert!(policy.contains(&format!(
                "style-src 'self' https://styles.example.test 'nonce-{nonce}'"
            )));
            assert!(policy.contains(&format!(
                "script-src http: https: 'nonce-{nonce}' 'strict-dynamic'"
            )));
            assert!(policy.contains("img-src 'self' data: blob: *"));
            assert!(policy.contains("default-src 'self' https://assets.example.test"));
            assert!(policy.contains("frame-ancestors 'self' https://portal.example.test"));
            assert!(policy.contains("frame-src 'self' about: https://player.example.test;"));
            assert!(!response.headers().contains_key("x-frame-options"));
            let html = markup(response).await?;
            assert!(html.contains(&format!("<style nonce=\"{nonce}\">/*module-first-style*/")));
            assert!(html.contains(&format!("<script nonce=\"{nonce}\">/*module-first-script*/")));
            assert_ne!(nonce, last_nonce);
            last_nonce = nonce;
        }
        SettingsRepo::new(&f.repo).set("app-public", &json!(true)).await?;
        h.add_reader(&f).await?;
        let path = "/settings/beans";
        assert!(
            markup(h.get(path, Some(MEMBER), "").await?)
                .await?
                .contains("beans-view")
        );
        let head = h.send(Method::HEAD, path, Some(MEMBER), "", &[], false).await?;
        assert_eq!(head.status(), StatusCode::OK);
        assert!(to_bytes(head.into_body(), 1024).await?.is_empty());
        assert_eq!(
            h.get(path, Some(READER), "").await?.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            h.get("/settings/missing", Some(MEMBER), "").await?.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            h.send(
                Method::POST,
                path,
                Some(MEMBER),
                "",
                &[("setting-app-custom-head", "<script>no</script>")],
                true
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
async fn custom_blocks_move_hide_reset_and_migrate_sparse_preferences() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        let location = "home-default";
        let path = "/layouts/home-default";
        let default = markup(h.get("/", Some(MEMBER), "").await?).await?;
        assert!(default.contains("theme-block-left") && default.contains("module-block-right"));
        let editor = markup(h.get(path, Some(MEMBER), "").await?).await?;
        assert!(editor.contains("data-block-id=\"theme-block\"") && editor.contains("A theme block"));

        for (position, expected) in [("right", Some("theme-block-right")), ("unused", None)] {
            let layout = format!(r#"{{"{position}":["theme-block"]}}"#);
            assert_eq!(
                h.send(Method::PUT, path, Some(MEMBER), "", &[("layout", &layout)], true)
                    .await?
                    .status(),
                StatusCode::FOUND
            );
            let html = markup(h.get("/", Some(MEMBER), "").await?).await?;
            assert_eq!(html.contains("theme-block-"), expected.is_some());
            if let Some(expected) = expected {
                assert!(html.contains(expected));
            }
        }
        SettingsRepo::new(&f.repo)
            .set_user(
                1,
                &format!("view-layout#{location}"),
                r#"{"unused":{"7":"builtin_home-recently-updated-pages"},"center":{"9":"theme-block"}}"#,
            )
            .await?;
        let migrated = markup(h.get("/", Some(MEMBER), "").await?).await?;
        assert!(migrated.contains("theme-block-center") && !migrated.contains("layout-block-visible"));
        assert_eq!(
            h.send(Method::PUT, &format!("{path}/reset"), Some(MEMBER), "", &[], true)
                .await?
                .status(),
            StatusCode::FOUND
        );
        let reset = markup(h.get("/", Some(MEMBER), "").await?).await?;
        assert!(reset.contains("theme-block-left") && reset.contains("layout-block-visible"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn page_attachments_follow_visibility_and_layout() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        h.add_reader(&f).await?;
        let repo = &f.repo;
        SettingsRepo::new(repo).set("app-public", &json!(true)).await?;
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &ContainerInput {name:"Attachment handbook",..Default::default()}).await?;
        let page = repo.create_page(&admin, book.entity.key.id, None, &PageInput {
            name:Some("Page with a file"), html:Some("<p>Some content</p>"), ..Default::default()
        }).await?;
        let table = f.table("attachments");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (name,path,extension,uploaded_to,external,`order`) VALUES ('Evidence file','test.txt','txt',?,0,1)")))
            .bind(page.entity.key.id).execute(&f.pool).await?;
        let path = format!("/books/{}/page/{}", book.entity.slug, page.entity.slug);
        let shown = markup(h.get(&path, Some(MEMBER), "").await?).await?;
        assert!(shown.contains("Evidence file") && shown.contains("/wiki/attachments/"));
        assert!(markup(h.get(&path, Some(READER), "").await?).await?.contains("Evidence file"));
        PermissionsUpdater::new(repo).update_entity_permissions(&admin, page.entity.key, &[EntityPermissionRule {
            role_id:3, ..Default::default()
        }], None).await?;
        let denied = h.get(&path, Some(READER), "").await?;
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        assert!(!String::from_utf8(to_bytes(denied.into_body(), 4 * 1024 * 1024).await?.to_vec())?.contains("Evidence file"));
        assert_eq!(h.send(Method::PUT, "/layouts/pages-show", Some(MEMBER), "",
            &[("layout",r#"{"unused":["builtin_pages-show-attachments"]}"#)], true).await?.status(), StatusCode::FOUND);
        assert!(!markup(h.get(&path, Some(MEMBER), "").await?).await?.contains("Evidence file"));
        Ok(())
    }).await
}

#[tokio::test]
async fn home_only_queries_visible_blocks_and_localizes_collapsed_activity() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, true).await?;
        let repo = &f.repo;
        let settings = SettingsRepo::new(repo);
        settings.set_user(1, "language", "fr").await?;
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &ContainerInput {name:"Home book",..Default::default()}).await?;
        let mut pages = Vec::new();
        for index in 0..9 {
            let name = format!("Fixture page {index}");
            pages.push(repo.create_page(&admin,book.entity.key.id,None,&PageInput {
                name:Some(&name),html:Some("<p>Home content</p>"),..Default::default()
            }).await?);
        }
        let table = f.table("activities");
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table}"))).execute(&f.pool).await?;
        for (event, page) in [("page_update",&pages[0]),("page_update",&pages[0]),("page_create",&pages[1]),("page_update",&pages[0])] {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (type,detail,user_id,ip,loggable_id,loggable_type,created_at) VALUES (?,'',1,'',?,'page',NOW() - INTERVAL 3 MINUTE)")))
                .bind(event).bind(page.entity.key.id).execute(&f.pool).await?;
        }
        let html = markup(h.get("/",Some(MEMBER),"").await?).await?;
        assert_eq!(html.matches("mounted-Fixture page").count(), 8);
        assert_eq!(html.matches("class=\"activity-list-item\"").count(), 3);
        assert!(html.contains("il y a 3 minutes"), "{html}");

        settings.set_user(1, "view-layout#home-default", r#"{"unused":["builtin_home-recent-activity"]}"#).await?;
        // Make the activity query fail if it runs despite the saved layout.
        let hidden = f.table("activities_hidden");
        sqlx::query(AssertSqlSafe(format!("RENAME TABLE {table} TO {hidden}"))).execute(&f.pool).await?;
        let result = h.get("/",Some(MEMBER),"").await;
        sqlx::query(AssertSqlSafe(format!("RENAME TABLE {hidden} TO {table}"))).execute(&f.pool).await?;
        let html = markup(result?).await?;
        assert_eq!(html.matches("mounted-Fixture page").count(), 8);
        assert!(!html.contains("class=\"activity-list-item\""));
        Ok(())
    }).await
}

#[tokio::test]
async fn legacy_audit_theme_overrides_keep_the_authorized_get() -> Result {
    live(|f| async move {
        let h = Harness::new(&f, false).await?;
        write(
            &h.temp.path().join("themes/test"),
            "settings/audit.blade.html",
            r#"@extends('layouts.simple')
@section('body')
<p>Theme audit: {{ filters.event }}</p>
@stop"#,
        )?;
        let path = "/settings/audit?event=page_create";
        let html = markup(h.get(path, Some(MEMBER), "").await?).await?;
        assert!(html.contains("Theme audit: page_create"));
        assert!(html.contains("<title>Audit Log | "));
        assert!(!html.contains("wire:snapshot"));
        h.add_reader(&f).await?;
        assert_eq!(
            h.get(path, Some(READER), "").await?.status(),
            StatusCode::FORBIDDEN
        );
        Ok(())
    })
    .await
}
