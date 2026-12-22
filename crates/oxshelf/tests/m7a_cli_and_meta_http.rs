//! Live BookStack maintenance and public metadata tests.

use crate::common::{Fixture, Result, live, live_bookstack};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    routing::get,
};
use laravel_rust_ldap_core::{LdapEntry, MockTransport};
use oxshelf::{Services, WebApp, cli, web_router};
use oxshelf_cache::{FileCache, FileSessions, SessionStore};
use oxshelf_core::{
    access::mfa::{AppKeyEncrypter, TotpRecord},
    config::OxShelfConfig,
    permissions::Permission,
    settings::SettingsRepo,
    sorting::{SortRuleOperation, SortRules},
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tower::ServiceExt;
use url::form_urlencoded;
use zip::{ZipWriter, write::SimpleFileOptions};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
// PHP Laravel encrypt() fixture from the MFA HTTP parity test, encrypted with KEY.
const LEGACY: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoidGVWN2xrWGxRWHczXC9hS0dZRnRHazcxOEg2Y0dEWk5LdHpBem1aQjlJZUU9IiwibWFjIjoiOGE3NTc5NGRlNWU0YTRlYTY5YjM5ZDliOWY0M2ZlM2IzMmY1OTk3MmY2ODQ3ZjY4MzViYzk4ZWYzOWNmMmM3NiIsInRhZyI6IiJ9";

fn config(f: &Fixture, extra: &[(&str, &str)]) -> Result<OxShelfConfig> {
    let table = f.table("users");
    let prefix = table.trim_matches('`').trim_end_matches("users");
    let mut pairs = vec![
        ("DB_TABLE_PREFIX", prefix),
        ("APP_URL", "https://wiki.example.test"),
        ("BCRYPT_ROUNDS", "4"),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
    ];
    pairs.extend_from_slice(extra);
    Ok(OxShelfConfig::from_pairs(pairs)?)
}

async fn command(
    f: &Fixture,
    config: &OxShelfConfig,
    root: &Path,
    args: &[&str],
    input: &str,
) -> Result<(u8, String, String)> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let pool = oxshelf_core::db::DbPool::from(f.pool.clone());
    let code = cli::run(
        &args,
        config,
        root,
        Some(&pool),
        &mut input.as_bytes(),
        &mut out,
        &mut err,
    )
    .await
    .map_err(|error| io::Error::other(error.to_string()))?;
    Ok((code, String::from_utf8(out)?, String::from_utf8(err)?))
}

async fn exec(f: &Fixture, sql: String) -> Result<u64> {
    Ok(sqlx::query(AssertSqlSafe(sql))
        .execute(&f.pool)
        .await?
        .last_insert_id())
}

async fn count(f: &Fixture, table: &'static str) -> Result<i64> {
    Ok(
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {}", f.table(table))))
            .fetch_one(&f.pool)
            .await?,
    )
}

async fn get_response(router: &Router, path: &str) -> Result<(StatusCode, axum::http::HeaderMap, String)> {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header(header::COOKIE, format!("oxshelf_session={}", "b".repeat(40)))
                .body(Body::empty())?,
        )
        .await?;
    let (parts, body) = response.into_parts();
    Ok((
        parts.status,
        parts.headers,
        String::from_utf8(to_bytes(body, 3 * 1024 * 1024).await?.to_vec())?,
    ))
}

fn router(
    f: &Fixture,
    config: OxShelfConfig,
    session_root: &Path,
    bad_cache: Option<&Path>,
) -> Result<Router> {
    let root = Path::new(ROOT);
    let mut services = Services::load(&config, root).map_err(|error| io::Error::other(error.to_string()))?;
    services.sessions = Box::new(FileSessions::new(session_root, Duration::from_secs(60)));
    if let Some(path) = bad_cache {
        services.cache = Box::new(FileCache::new(path));
    }
    Ok(web_router(WebApp::new(config, f.repo.clone(), services, root)?))
}

#[tokio::test]
async fn metadata_is_mount_aware_escaped_and_stateless() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let temp = tempfile::tempdir()?;
        let settings = SettingsRepo::new(&f.repo);
        let id = "b".repeat(40);
        let sessions = FileSessions::new(temp.path(), Duration::from_secs(60));
        let unchanged = br#"{"csrf":"fixture","user_id":null}"#;
        sessions.write(&id, unchanged)?;

        for (mount, url, dark) in [
            ("", "https://wiki.example.test", false),
            ("/wiki", "https://wiki.example.test/wiki", true),
        ] {
            let router = router(
                &f,
                config(
                    &f,
                    &[
                        ("APP_URL", url),
                        ("APP_DEFAULT_DARK_MODE", if dark { "true" } else { "false" }),
                    ],
                )?,
                temp.path(),
                None,
            )?;
            let (code, h, body) = get_response(&router, &format!("{mount}/status")).await?;
            assert_eq!(code, StatusCode::OK);
            assert_eq!(h[header::CACHE_CONTROL], "no-store");
            assert!(h.get(header::SET_COOKIE).is_none());
            assert_eq!(
                serde_json::from_str::<Value>(&body)?,
                json!({"database": true,"cache": true,"session": true})
            );
            settings.set("app-name", &json!("É<&>0123456789世界tag")).await?;
            settings.set("app-dark-mode", &json!(!dark)).await?;
            settings.set("app-color-dark", &json!("#123456")).await?;
            settings
                .set("app-icon-32", &json!("/uploads/test.png?a=1&b=2"))
                .await?;
            let (code, h, body) = get_response(&router, &format!("{mount}/manifest.json")).await?;
            assert_eq!(code, StatusCode::OK);
            assert!(h.get(header::SET_COOKIE).is_none());
            let manifest: Value = serde_json::from_str(&body)?;
            assert_eq!(manifest["scope"], format!("{mount}/"));
            assert_eq!(manifest["start_url"], "./");
            assert_eq!(
                manifest["background_color"],
                if dark { "#111111" } else { "#F2F2F2" }
            );
            assert_eq!(manifest["theme_color"], if dark { "#123456" } else { "#206ea7" });
            assert_eq!(manifest["launch_handler"]["client_mode"], "focus-existing");
            assert_eq!(manifest["icons"].as_array().map(Vec::len), Some(6));
            assert_eq!(
                manifest["icons"][0]["src"],
                format!("{mount}/uploads/test.png?a=1&b=2")
            );
            assert_eq!(manifest["icons"][5]["src"], format!("{url}/favicon.ico"));
            let (code, h, body) = get_response(&router, &format!("{mount}/opensearch.xml")).await?;
            assert_eq!(code, StatusCode::OK);
            assert_eq!(
                h[header::CONTENT_TYPE],
                "application/opensearchdescription+xml; charset=utf-8"
            );
            assert!(body.contains("<ShortName>É&lt;&amp;&gt;0123456789世</ShortName>"));
            assert!(body.contains("<Description>Search É&lt;&amp;&gt;"));
            assert_eq!(body.matches("<Image ").count(), 5);
            assert!(body.contains("a=1&amp;b=2"));
            assert!(body.contains(&format!("{url}/search?term={{searchTerms}}")));
            let (code, h, body) = get_response(&router, &format!("{mount}/licenses")).await?;
            assert_eq!(code, StatusCode::OK);
            assert!(h[header::CONTENT_SECURITY_POLICY].to_str()?.contains("'nonce-"));
            for notice in [
                "OxShelf MIT License",
                "BookStack MIT License",
                "registered trade mark",
                "Rust crate licenses",
                "OxShelf Editor JavaScript",
                "Lucide and Feather Icons",
                "Livewire CSS",
                "Google Material Icons",
            ] {
                assert!(body.contains(notice), "missing {notice}");
            }
            assert_eq!(sessions.read(&id)?.as_deref(), Some(unchanged.as_slice()));
            assert_eq!(std::fs::read_dir(temp.path())?.count(), 1);
        }
        let broken = temp.path().join("not-a-directory");
        std::fs::write(&broken, b"not a directory")?;
        let bad = router(&f, config(&f, &[])?, &broken, Some(&broken))?;
        let (code, h, body) = get_response(&bad, "/status").await?;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(h.get(header::SET_COOKIE).is_none());
        assert_eq!(
            serde_json::from_str::<Value>(&body)?,
            json!({"database": true,"cache": false,"session": false})
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_status_requests_do_not_accumulate_file_cache_shards() -> Result {
    live(|f| async move {
        let temp = tempfile::tempdir()?;
        let cache = temp.path().join("cache");
        let sess = temp.path().join("sessions");
        let router = router(&f, config(&f, &[])?, &sess, Some(&cache))?;
        assert_eq!(get_response(&router, "/status").await?.0, StatusCode::OK);
        let directories = || -> Result<Vec<_>> {
            let mut paths = std::fs::read_dir(&cache)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()?;
            paths.sort();
            Ok(paths)
        };
        let initial = directories()?;
        let results =
            futures_util::future::try_join_all((0..64).map(|_| get_response(&router, "/status"))).await?;
        assert!(results.iter().all(|(code, _, _)| *code == StatusCode::OK));
        assert_eq!(directories()?, initial);
        assert!(!cache.join("_bounded").exists());
        assert!(initial.iter().all(|path| !path.is_dir()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn robots_tri_state() -> Result {
    live(|f| async move {
        let temp = tempfile::tempdir()?;
        let settings = SettingsRepo::new(&f.repo);
        for public in [false, true] {
            settings.set("app-public", &json!(public)).await?;
            for override_value in [None, Some(false), Some(true)] {
                let extra = override_value
                    .map(|value| vec![("ALLOW_ROBOTS", if value { "true" } else { "false" })])
                    .unwrap_or_default();
                let router = router(&f, config(&f, &extra)?, temp.path(), None)?;
                let (code, headers, body) = get_response(&router, "/robots.txt").await?;
                assert_eq!(code, StatusCode::OK);
                assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
                assert_eq!(
                    body,
                    if override_value.unwrap_or(public) {
                        "User-agent: *\nDisallow:\n"
                    } else {
                        "User-agent: *\nDisallow: /\n"
                    }
                );
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn clear_commands_cascade_and_honor_revision_selection() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let config = config(&f, &[])?;
        let root = Path::new(ROOT);
        let activity = exec(
            &f,
            format!(
                "INSERT INTO {} (type,detail,user_id,ip) VALUES ('fixture','',1,'')",
                f.table("activities")
            ),
        )
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (activity_id,client_id,client_name,client_family,client_verdict)
            VALUES (?,'test','Test','other','unverified')",
            f.table("mcp_activity_attributions")
        )))
        .bind(activity)
        .execute(&f.pool)
        .await?;
        exec(
            &f,
            format!(
                "INSERT INTO {} (user_id,viewable_id,viewable_type,views) VALUES (1,1,'page',1)",
                f.table("views")
            ),
        )
        .await?;
        exec(
            &f,
            format!(
                "INSERT INTO {} (page_id,name,html,text,slug,book_slug,type,markdown,revision_number) VALUES
            (1,'page','','','page','book','version','',1),(1,'page','','','page','book','update_draft','',2)",
                f.table("page_revisions")
            ),
        )
        .await?;
        assert_eq!(
            command(&f, &config, root, &["bookstack:clear-activity"], "")
                .await?
                .0,
            0
        );
        assert_eq!(count(&f, "activities").await?, 0);
        assert_eq!(count(&f, "mcp_activity_attributions").await?, 0);
        assert_eq!(
            command(&f, &config, root, &["bookstack:clear-views"], "")
                .await?
                .0,
            0
        );
        assert_eq!(count(&f, "views").await?, 0);
        assert_eq!(
            command(&f, &config, root, &["bookstack:clear-revisions"], "")
                .await?
                .0,
            0
        );
        assert_eq!(count(&f, "page_revisions").await?, 1);
        assert_eq!(
            command(&f, &config, root, &["bookstack:clear-revisions", "-a"], "")
                .await?
                .0,
            0
        );
        assert_eq!(count(&f, "page_revisions").await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn create_admin_for_both_seeds_and_delete_only_non_admin_users() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let config = config(&f, &[])?;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        exec(
            &f,
            format!(
                "UPDATE {} SET email='admin@example.invalid' WHERE id=1",
                f.table("users")
            ),
        )
        .await?;
        let create = [
            "bookstack:create-admin",
            "--initial",
            "--email=owner@example.test",
            "--name=New Owner",
            "--password=a-long-passphrase",
            "-n",
        ];
        assert_eq!(command(&f, &config, root, &create, "").await?.0, 0);
        assert_eq!(command(&f, &config, root, &create, "").await?.0, 2);
        let account = f
            .repo
            .user(1)
            .await?
            .ok_or_else(|| io::Error::other("missing initial admin"))?;
        assert_eq!(account.email, "owner@example.test");
        assert!(account.email_confirmed);
        exec(
            &f,
            format!(
                "UPDATE {} SET email='admin@admin.com' WHERE id=1",
                f.table("users")
            ),
        )
        .await?;
        let (code, password, _) = command(
            &f,
            &config,
            root,
            &[
                "bookstack:create-admin",
                "--initial",
                "--email=bookstack@example.test",
                "--generate-password",
            ],
            "",
        )
        .await?;
        assert_eq!(code, 0);
        assert_eq!(password.trim().len(), 32);
        assert_eq!(
            f.repo.user(1).await?.map(|user| user.email).as_deref(),
            Some("bookstack@example.test")
        );
        let admin = f.repo.user_context(1).await?;
        let guest = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Reader",
                    email: "reader@example.test",
                    password: Some("example-pass"),
                    role_ids: &[],
                },
            )
            .await?;
        let (code, _, _) = command(
            &f,
            &config,
            root,
            &["bookstack:create-admin", "--external-auth-id=external"],
            "secondary@example.test\nSecondary\n",
        )
        .await?;
        assert_eq!(code, 0);
        assert_eq!(count(&f, "users").await?, 4);
        assert_eq!(
            command(&f, &config, root, &["bookstack:delete-users", "-f"], "")
                .await?
                .0,
            0
        );
        assert!(f.repo.user(guest.id).await?.is_none());
        assert_eq!(count(&f, "users").await?, 3);
        assert!(
            command(
                &f,
                &config,
                root,
                &[
                    "bookstack:create-admin",
                    "--email=no@example.test",
                    "--name=Tester",
                    "--password=ééé"
                ],
                ""
            )
            .await
            .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn external_id_only_admins_can_establish_sessions_and_keep_passwords_private() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let base_config = config(&f, &[])?;
        let temp = tempfile::tempdir()?;
        let ldap_config = config(
            &f,
            &[
                ("AUTH_METHOD", "ldap"),
                ("LDAP_SERVER", "ldaps://ldap.example.test"),
                ("LDAP_BASE_DN", "dc=example,dc=test"),
                ("LDAP_USER_FILTER", "(&(uid={user}))"),
                ("LDAP_ID_ATTRIBUTE", "uid"),
                ("LDAP_EMAIL_ATTRIBUTE", "mail"),
                ("LDAP_DISPLAY_NAME_ATTRIBUTE", "cn"),
            ],
        )?;
        let transport = Arc::new(
            MockTransport::new()
                .with_allow_anonymous(true)
                .with_credential("uid=initial-sso,dc=example,dc=test", "initial-ldap-secret")
                .with_credential("uid=fresh-sso,dc=example,dc=test", "fresh-ldap-secret")
                .with_search_result(
                    r"(&(uid=\69\6e\69\74\69\61\6c\2d\73\73\6f))",
                    vec![
                        LdapEntry::new("uid=initial-sso,dc=example,dc=test")
                            .with_attr("uid", ["initial-sso"])
                            .with_attr("mail", ["initial-admin@example.test"])
                            .with_attr("cn", ["Initial External Admin"]),
                    ],
                )
                .with_search_result(
                    r"(&(uid=\66\72\65\73\68\2d\73\73\6f))",
                    vec![
                        LdapEntry::new("uid=fresh-sso,dc=example,dc=test")
                            .with_attr("uid", ["fresh-sso"])
                            .with_attr("mail", ["fresh-admin@example.test"])
                            .with_attr("cn", ["Fresh External Admin"]),
                    ],
                ),
        );
        let root = Path::new(ROOT);
        let mut services =
            Services::load(&ldap_config, root).map_err(|error| io::Error::other(error.to_string()))?;
        services.sessions = Box::new(FileSessions::new(temp.path(), Duration::from_secs(60)));
        let app = web_router(
            WebApp::new(ldap_config, f.repo.clone(), services, root)?.with_ldap_transport(transport),
        );

        for (extra, email, name, external, ldap_pass) in [
            (
                Some("--initial"),
                "initial-admin@example.test",
                "Initial External Admin",
                "initial-sso",
                "initial-ldap-secret",
            ),
            (
                None,
                "fresh-admin@example.test",
                "Fresh External Admin",
                "fresh-sso",
                "fresh-ldap-secret",
            ),
        ] {
            let email_arg = format!("--email={email}");
            let name_arg = format!("--name={name}");
            let external_arg = format!("--external-auth-id={external}");
            let mut args = vec![
                "bookstack:create-admin",
                &email_arg,
                &external_arg,
                &name_arg,
                "-n",
            ];
            args.extend(extra);
            let (code, out, err) = command(&f, &base_config, temp.path(), &args, "").await?;
            assert_eq!(code, 0);
            assert_eq!(out, "Admin account configured.\n");
            assert!(err.is_empty());
            let (id, hash, external_id): (u32, String, String) = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT id,password,external_auth_id FROM {} WHERE email=?",
                f.table("users")
            )))
            .bind(email)
            .fetch_one(&f.pool)
            .await?;
            assert_eq!(id == 1, extra.is_some());
            assert_eq!(external_id, external);
            assert!(hash.starts_with("$2"));

            // Exercise the full external HTTP login flow and access an admin-only route.
            let login_page = app
                .clone()
                .oneshot(Request::builder().uri("/login").body(Body::empty())?)
                .await?;
            assert_eq!(login_page.status(), StatusCode::OK);
            let guest_cookie = session_cookie(login_page.headers())?;
            let login_html =
                String::from_utf8(to_bytes(login_page.into_body(), 3 * 1024 * 1024).await?.to_vec())?;
            let csrf = extract_csrf(&login_html)?;
            let form_body = form_urlencoded::Serializer::new(String::new())
                .append_pair("_token", &csrf)
                .append_pair("username", external)
                .append_pair("password", ldap_pass)
                .finish();
            let post_login = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/login")
                        .header(header::COOKIE, &guest_cookie)
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(Body::from(form_body))?,
                )
                .await?;
            assert_eq!(post_login.status(), StatusCode::FOUND);
            assert_eq!(post_login.headers()[header::LOCATION], "/");
            let auth_cookie = session_cookie(post_login.headers())?;
            assert_ne!(auth_cookie, guest_cookie);
            let users_page = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/settings/users")
                        .header(header::COOKIE, &auth_cookie)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(users_page.status(), StatusCode::OK);
            let users_html =
                String::from_utf8(to_bytes(users_page.into_body(), 3 * 1024 * 1024).await?.to_vec())?;
            assert!(
                users_html.contains(name),
                "expected admin name in /settings/users"
            );
            assert!(
                users_html.contains(email),
                "expected admin email in /settings/users"
            );
        }
        let (code, output, _) = command(
            &f,
            &base_config,
            temp.path(),
            &[
                "bookstack:create-admin",
                "--email=generated-admin@example.test",
                "--name=Generated Admin",
                "--external-auth-id=generated-sso",
                "--generate-password",
                "-n",
            ],
            "",
        )
        .await?;
        assert_eq!(code, 0);
        assert_eq!(output.trim_end().len(), 32);
        assert!(
            f.repo
                .verify_standard_credentials("generated-admin@example.test", output.trim_end())
                .await?
                .is_some()
        );
        Ok(())
    })
    .await
}

fn session_cookie(headers: &axum::http::HeaderMap) -> Result<String> {
    for value in headers.get_all(header::SET_COOKIE) {
        let text = value.to_str()?;
        if let Some(pair) = text.split(';').next()
            && pair.starts_with("oxshelf_session=")
        {
            return Ok(pair.to_owned());
        }
    }
    Err(io::Error::other("missing oxshelf_session cookie").into())
}

fn extract_csrf(html: &str) -> Result<String> {
    crate::inertia_test::extract_csrf(html)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("missing CSRF input").into())
}

#[tokio::test]
async fn create_admin_enforces_character_minimum_and_utf8_byte_maximum() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let config = config(&f, &[])?;
        let root = tempfile::tempdir()?;
        for (index, password, valid) in [
            ("seven", "界".repeat(7), false),
            ("eight", "界".repeat(8), true),
            ("at-max", format!("{}xy", "界".repeat(23)), true),
            ("over-max", "界".repeat(24), false),
        ] {
            let email = format!("{index}@example.test");
            let result = command(
                &f,
                &config,
                root.path(),
                &[
                    "bookstack:create-admin",
                    "--name=Multibyte Admin",
                    &format!("--email={email}"),
                    &format!("--password={password}"),
                    "-n",
                ],
                "",
            )
            .await;
            if valid {
                assert_eq!(result?.0, 0);
                assert!(
                    f.repo
                        .verify_standard_credentials(&email, &password)
                        .await?
                        .is_some()
                );
            } else {
                assert!(result.is_err());
            }
        }
        Ok(())
    })
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn create_admin_reads_a_password_on_a_real_pty_without_echo() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let root = tempfile::tempdir()?;
        let config = config(&f, &[])?;
        let url = url::Url::parse(&std::env::var("TEST_MYSQL_URL")?)?;
        let user = urlencoding_component(url.username())?;
        let password = urlencoding_component(url.password().unwrap_or_default())?;
        let database = urlencoding_component(url.path().trim_start_matches('/'))?;
        let port = url.port().unwrap_or(3306).to_string();
        let typed = "terminal-passphrase-9!";
        let host = url
            .host_str()
            .ok_or_else(|| io::Error::other("no test DB host"))?
            .to_owned();
        let prefix = config.table_prefix().as_str().to_owned();
        let root_dir = root.path().to_path_buf();
        let signal_gate = root.path().join("db-lock-observed");
        let signal_gate_env = signal_gate.clone();
        let run_pty_mode = move |mode: &str| -> Result<std::process::Output> {
            Ok(std::process::Command::new("python3")
                .arg("-c")
                .arg(include_str!("support/admin_password_pty.py"))
                .arg(env!("CARGO_BIN_EXE_oxshelf"))
                .arg(mode)
                .env("OXSHELF_PTY_PASSWORD", typed)
                .env("OXSHELF_PTY_SIGNAL_GATE", &signal_gate_env)
                .env("DB_CONNECTION", "mysql")
                .env_remove("DB_SOCKET")
                .env("DB_HOST", &host)
                .env("DB_PORT", &port)
                .env("DB_USERNAME", &user)
                .env("DB_PASSWORD", &password)
                .env("DB_DATABASE", &database)
                .env("DB_TABLE_PREFIX", &prefix)
                .env("BCRYPT_ROUNDS", "4")
                .env("APP_URL", "https://wiki.example.test")
                .current_dir(&root_dir)
                .output()?)
        };
        let output = run_pty_mode("prompt_and_normal")?;
        assert!(
            output.status.success(),
            "PTY prompt/normal test failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output
                .stdout
                .windows(b"Admin account configured.".len())
                .any(|line| line == b"Admin account configured.")
        );
        for absent in ["interrupted@example.test", "sigterm@example.test"] {
            let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {} WHERE email=?",
                f.table("users")
            )))
            .bind(absent)
            .fetch_one(&f.pool)
            .await?;
            assert_eq!(count, 0, "{absent} should not be created when interrupted");
        }
        // Hold the domain lock so create-admin blocks inside provision_admin after password entry,
        // wait until the DB actually shows the child blocked on that lock, then trigger Ctrl-C.
        let mut locker = f.pool.begin().await?;
        let locker_id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
            .fetch_one(&mut *locker)
            .await?;
        let roles_table = f.table("roles");
        let _: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles_table} WHERE system_name='admin' FOR UPDATE"
        )))
        .fetch_one(&mut *locker)
        .await?;
        let locked_task = tokio::task::spawn_blocking(move || run_pty_mode("locked_provisioning"));
        let wait_pattern = format!("SELECT id FROM {roles_table} WHERE system_name=%FOR UPDATE");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut observed_wait = false;
        while tokio::time::Instant::now() < deadline {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM information_schema.PROCESSLIST
                 WHERE ID <> ? AND ID <> CONNECTION_ID() AND INFO LIKE ?)",
            )
            .bind(locker_id)
            .bind(&wait_pattern)
            .fetch_one(&f.pool)
            .await?;
            if waiting {
                observed_wait = true;
                std::fs::write(&signal_gate, b"go")?;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            observed_wait,
            "timed out waiting for create-admin to block on {roles_table} FOR UPDATE"
        );
        let locked_output = locked_task
            .await
            .map_err(|error| io::Error::other(error.to_string()))??;
        locker.rollback().await?;
        assert!(
            locked_output.status.success(),
            "PTY locked-provisioning interrupt test failed: {}",
            String::from_utf8_lossy(&locked_output.stderr)
        );
        let locked_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {} WHERE email='locked-interrupt@example.test'",
            f.table("users")
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(locked_count, 0);
        assert!(
            !output
                .stdout
                .windows(typed.len())
                .any(|line| line == typed.as_bytes())
        );
        assert!(
            f.repo
                .verify_standard_credentials("terminal@example.test", typed)
                .await?
                .is_some()
        );
        Ok(())
    })
    .await
}

#[cfg(unix)]
fn urlencoding_component(encoded: &str) -> Result<String> {
    Ok(percent_encoding::percent_decode_str(encoded)
        .decode_utf8()?
        .into_owned())
}

#[tokio::test]
async fn reset_mfa_bumps_epoch_revokes_grant_and_clears_session() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let temp = tempfile::tempdir()?;
        let config = config(&f, &[])?;
        let sessions_path = temp.path().join("storage/framework/sessions");
        let sessions = FileSessions::new(sessions_path, Duration::from_secs(60));
        let id = "k".repeat(40);
        sessions.write(&id, br#"{"csrf":"fixture","user_id":1,"flash":{},"old":{},"errors":{}}"#)?;
        let clients = f.table("mcp_oauth_clients");
        let grants = f.table("mcp_grants");
        exec(&f, format!("INSERT INTO {clients} (id,client_id,registration,redirect_uris,family) VALUES ('TESTCLIENT','test','static','[]','other')")).await?;
        exec(&f, format!("INSERT INTO {grants} (id,mcp_oauth_client_id,user_id,scopes,family) VALUES ('TESTGRANT','TESTCLIENT',1,'[]','other')")).await?;
        exec(&f, format!("INSERT INTO {} (user_id,method,value) VALUES (1,'totp','fixture')", f.table("mfa_values"))).await?;
        let settings = SettingsRepo::new(&f.repo);
        let epoch = settings.get("user:1:security_epoch").await?
            .as_str().and_then(|stored| stored.parse::<u64>().ok()).unwrap_or(0);
        assert_eq!(command(&f, &config, temp.path(), &["bookstack:reset-mfa", "--id=1"], "n\n").await?.0, 1);
        assert_eq!(count(&f, "mfa_values").await?, 1);
        assert_eq!(command(&f, &config, temp.path(), &["bookstack:reset-mfa", "--email=admin@example.test", "-f"], "").await?.0, 0);
        assert_eq!(count(&f, "mfa_values").await?, 0);
        assert_eq!(settings.get("user:1:security_epoch").await?.as_str(), Some((epoch + 1).to_string().as_str()));
        let revoked: bool = sqlx::query_scalar(AssertSqlSafe(format!("SELECT revoked_at IS NOT NULL FROM {grants} WHERE id='TESTGRANT'"))).fetch_one(&f.pool).await?;
        assert!(revoked);
        let activity: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT type FROM {}", f.table("activities")))).fetch_one(&f.pool).await?;
        assert_eq!(activity, "user_mfa_reset");
        assert!(sessions.read(&id)?.is_none());
        Ok(())
    }).await
}

async fn sample_book(f: &Fixture, body: &str) -> Result {
    let entities = f.table("entities");
    let containers = f.table("entity_container_data");
    exec(f, format!("INSERT INTO {entities} (id,type,name,slug,book_id,priority,created_by,updated_by,owned_by) VALUES
        (1,'bookshelf','Shelf','shelf',NULL,0,1,1,1),(1,'book','Book','book',NULL,0,1,1,1),
        (1,'page','Zulu','page',1,0,1,1,1),(2,'page','Alpha','alpha',1,1,1,1,1)")).await?;
    exec(f, format!("INSERT INTO {containers} (entity_id,entity_type,description,description_html) VALUES (1,'bookshelf','',''),(1,'book','','')")).await?;
    let pages = f.table("entity_page_data");
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {pages} (page_id,draft,template,revision_count,editor,html,text,markdown)
        VALUES (1,0,0,1,'markdown',?,?,?),(2,0,0,1,'wysiwyg','','','')"
    )))
    .bind(body)
    .bind(body)
    .bind(body)
    .execute(&f.pool)
    .await?;
    exec(
        f,
        format!(
            "INSERT INTO {} (bookshelf_id,book_id,`order`) VALUES (1,1,0)",
            f.table("bookshelves_books")
        ),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn url_updates_literal_html_markdown_and_json_and_emits_safe_encoding_sql() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let dir = tempfile::tempdir()?;
        let config = config(&f, &[])?;
        let old = "https://old.example.test/wiki";
        let new = "https://new.example.test/wiki/docs";
        sample_book(&f, old).await?;
        let values = [
            ("attachments", "path", "INSERT INTO @ (name,path,extension,uploaded_to,external,`order`) VALUES ('file',?,'',1,1,0)"),
            ("entity_container_data", "description_html", "UPDATE @ SET description_html=?"),
            ("page_revisions", "markdown", "INSERT INTO @ (page_id,name,html,text,slug,book_slug,markdown,revision_number) VALUES (1,'','','','','',?,1)"),
            ("images", "url", "INSERT INTO @ (name,url,path,type) VALUES ('image',?,'/uploads/images/gallery/image.png','gallery')"),
            ("comments", "html", "INSERT INTO @ (commentable_id,commentable_type,html,content_ref,archived) VALUES (1,'page',?,'',0)"),
        ];
        for (table, _, statement) in values {
            sqlx::query(AssertSqlSafe(statement.replace('@', &f.table(table)))).bind(old).execute(&f.pool).await?;
        }
        let settings = f.table("settings");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {settings} (setting_key,value,type) VALUES ('url-audit',?,'array')")))
            .bind(r#"["https:\/\/old.example.test\/wiki"]"#).execute(&f.pool).await?;
        for (key, value, kind) in [
            ("php-url", r#"{"nested":["https:\/\/old.example.test\/wiki\/logo.png"]}"#, "array"),
            ("rust-url", r#"{"nested":["https://old.example.test/wiki/logo.png"]}"#, "string"),
            ("plain-url", "https://old.example.test/wiki/logo.png", "string"),
        ] {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {settings} (setting_key,value,type) VALUES (?,?,?)")))
                .bind(key).bind(value).bind(kind).execute(&f.pool).await?;
        }
        for invalid in [
            "https://bad.example.test/\"url",
            "https://bad.example.test/it's",
            "https://bad.example.test/\\url",
            "https://bad.example.test/ url",
            "https://bad.example.test/\x1f",
            "https://bad.example.test/\x7f",
        ] {
            for (from, to) in [(old, invalid), (invalid, new)] {
                assert!(command(&f, &config, dir.path(), &["bookstack:update-url", from, to, "-f"], "").await.is_err());
            }
        }
        let (code, _, warn) = command(&f, &config, dir.path(), &["bookstack:update-url", old, new, "-f"], "").await?;
        assert_eq!(code, 0);
        assert!(warn.contains("APP_URL differs"));
        for (table, column) in values.into_iter().map(|(table, col, _)| (table, col))
            .chain([("entity_page_data", "html"), ("entity_page_data", "markdown")]) {
            let table = f.table(table);
            let actual: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT {column} FROM {table} WHERE {column}<>'' LIMIT 1")))
                .fetch_one(&f.pool).await?;
            assert_eq!(actual, new);
        }
        let actual: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT value FROM {settings} WHERE setting_key='url-audit'"))).fetch_one(&f.pool).await?;
        assert_eq!(serde_json::from_str::<Value>(&actual)?, json!([new]));
        for (key, is_json) in [("php-url", true), ("rust-url", true), ("plain-url", false)] {
            let value: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT value FROM {settings} WHERE setting_key=?")))
                .bind(key).fetch_one(&f.pool).await?;
            if is_json {
                assert_eq!(serde_json::from_str::<Value>(&value)?, json!({"nested":[format!("{new}/logo.png")]}));
            } else {
                assert_eq!(value, format!("{new}/logo.png"));
            }
        }
        let (code, ddl, _) = command(&f, &config, dir.path(), &["bookstack:db-utf8mb4", "--database=mysql"], "").await?;
        assert_eq!(code, 0);
        assert!(ddl.contains(&format!("ALTER TABLE {} CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;\nALTER TABLE {} MODIFY COLUMN external_auth_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin", f.table("users"), f.table("users"))));
        assert_eq!(ddl.matches(" CONVERT TO ").count(), 41);
        assert!(!ddl.contains("mcp_"));
        assert!(command(&f, &config, dir.path(), &["bookstack:db-utf8mb4", "--database=other"], "").await.is_err());
        Ok(())
    }).await
}

#[tokio::test]
async fn sort_and_shelf_commands_follow_composite_entity_keys_and_rebuild_indexes() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let config = config(&f, &[])?;
        let root = Path::new(ROOT);
        sample_book(
            &f,
            r#"<a href="https://wiki.example.test/books/book/page/alpha">Alpha linked</a>"#,
        )
        .await?;
        let id = SortRules::new(&f.repo)
            .save(
                &f.repo.user_context(1).await?,
                None,
                "Sort by name",
                SortRuleOperation::NameAsc.as_str(),
            )
            .await?;
        let (_, listing, _) = command(&f, &config, root, &["bookstack:assign-sort-rule"], "").await?;
        assert!(listing.contains("Sort by name"));
        assert_eq!(
            command(
                &f,
                &config,
                root,
                &[
                    "bookstack:assign-sort-rule",
                    &id.to_string(),
                    "--books-without-sort",
                    "-n"
                ],
                ""
            )
            .await?
            .0,
            0
        );
        let sort_rule: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT sort_rule_id FROM {} WHERE entity_type='book' AND entity_id=1",
            f.table("entity_container_data")
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(sort_rule, id);
        let first: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT name FROM {} WHERE type='page' ORDER BY priority LIMIT 1",
            f.table("entities")
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(first, "Alpha");
        exec(
            &f,
            format!(
                "INSERT INTO {} (entity_id,entity_type,role_id,`view`) VALUES (1,'bookshelf',2,1)",
                f.table("entity_permissions")
            ),
        )
        .await?;
        assert_eq!(
            command(
                &f,
                &config,
                root,
                &["bookstack:copy-shelf-permissions", "-s", "shelf"],
                ""
            )
            .await?
            .0,
            0
        );
        let copied: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {} WHERE entity_type='book' AND entity_id=1 AND role_id=2 AND `view`=1",
            f.table("entity_permissions")
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(copied, 1);
        for (name, table) in [
            ("permissions", "joint_permissions"),
            ("references", "references"),
            ("search", "search_terms"),
        ] {
            let (code, output, _) = command(
                &f,
                &config,
                root,
                &[&format!("bookstack:regenerate-{name}"), "--database", "mysql"],
                "",
            )
            .await?;
            assert_eq!(code, 0);
            assert!(output.contains("Rebuilding"));
            assert!(count(&f, table).await? > 0, "{name} did not rebuild");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cleanup_preserves_image_ids_in_pages_and_revisions_and_referenced_avatars() -> Result {
    live(|f| async move {
        f.install_oxshelf().await?;
        let root = tempfile::tempdir()?;
        let config = config(&f, &[("STORAGE_TYPE", "local_secure_restricted")])?;
        sample_book(&f, r#"<img src="/uploads/images/gallery/current.png">"#).await?;
        exec(&f, format!("INSERT INTO {} (page_id,name,html,text,slug,book_slug,markdown,revision_number) VALUES (1,'','history.png','','','','',1)", f.table("page_revisions"))).await?;
        let folder = root.path().join("storage/uploads/images/gallery");
        std::fs::create_dir_all(&folder)?;
        let mut base_ids = std::collections::BTreeMap::new();
        for (name, kind) in [
            ("current", "gallery"),
            ("history", "gallery"),
            ("unused", "drawio"),
            ("book", "cover_book"),
            ("shelf", "cover_bookshelf"),
            ("user", "user"),
            ("system", "system"),
            ("book-desc-gallery", "gallery"),
        ] {
            let id = sqlx::query(AssertSqlSafe(format!("INSERT INTO {} (name,path,url,type,uploaded_to) VALUES (?,?,?, ?,1)", f.table("images"))))
                .bind(name).bind(format!("/uploads/images/gallery/{name}.png")).bind(format!("https://wiki.example.test/images/{name}.png"))
                .bind(kind).execute(&f.pool).await?.last_insert_id();
            base_ids.insert(name, id);
            std::fs::write(folder.join(format!("{name}.png")), b"fixture")?;
        }
        let users = f.table("users");
        let images = f.table("images");
        exec(&f, format!("UPDATE {users} SET image_id=(SELECT id FROM {images} WHERE name='user') WHERE id=1")).await?;
        let mut drawings = Vec::new();
        for name in [
            "current-drawing",
            "revision-drawing",
            "encoded-drawing",
            "nearby-drawing",
            "book-desc-drawing",
            "chapter-desc-drawing",
            "unquoted-page-drawing",
            "unquoted-nearby-drawing",
            "escaped-unquoted-rev-drawing",
            "escaped-unquoted-nearby-drawing",
        ] {
            let id = sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {images} (name,path,url,type,uploaded_to) VALUES (?,?,?,'drawio',1)"
            )))
                .bind(name).bind(format!("/uploads/images/gallery/{name}.png")).bind("https://wiki.example.test/preview")
                .execute(&f.pool).await?.last_insert_id();
            drawings.push(id);
            std::fs::write(folder.join(format!("{name}.png")), b"fixture")?;
        }
        exec(
            &f,
            format!(
                "INSERT INTO {} (id,type,name,slug,book_id,priority,created_by,updated_by,owned_by)
                 VALUES (1,'chapter','Chapter','chapter',1,0,1,1,1)",
                f.table("entities")
            ),
        )
        .await?;
        let containers = f.table("entity_container_data");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {containers} SET description_html=? WHERE entity_type='book' AND entity_id=1"
        )))
        .bind(format!(
            r#"<div drawio-diagram="{}"><img src="/preview"></div><img src="book-desc-gallery.png">"#,
            drawings[4]
        ))
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {containers} (entity_id,entity_type,description,description_html) VALUES (1,'chapter','',?)"
        )))
        .bind(format!("<div drawio-diagram={}><img src=/preview></div>", drawings[5]))
        .execute(&f.pool)
        .await?;
        let pages = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET html=CONCAT(html, ?), markdown=? WHERE page_id=1")))
            .bind(format!(
                r#"<div drawio-diagram="{}"><img src="/preview"></div><div drawio-diagram={} class="d"><img src="/p"></div><div drawio-diagram={}0></div>"#,
                drawings[0], drawings[6], drawings[7]
            ))
            .bind(format!("&lt;div drawio-diagram=&#x22;{}&quot;&gt; <img drawio-diagram='{}0'>", drawings[2], drawings[3]))
            .execute(&f.pool).await?;
        let revisions = f.table("page_revisions");
        sqlx::query(AssertSqlSafe(format!("UPDATE {revisions} SET markdown=? WHERE page_id=1")))
            .bind(format!(
                "<div drawio-diagram='{}'><img src='/preview'></div> &lt;div drawio-diagram={}&gt; &lt;div drawio-diagram={}0&gt;",
                drawings[1], drawings[8], drawings[9]
            ))
            .execute(&f.pool).await?;
        let (_, output, _) = command(&f, &config, root.path(), &["bookstack:cleanup-images", "-v"], "").await?;
        assert!(output.contains("unused.png"));
        assert!(output.contains("nearby-drawing.png"));
        assert!(output.contains("unquoted-nearby-drawing.png"));
        assert!(output.contains("escaped-unquoted-nearby-drawing.png"));
        assert!(!output.contains("history.png"));
        assert!(!output.contains("revision-drawing.png"));
        assert!(!output.contains("escaped-unquoted-rev-drawing.png"));
        assert!(!output.contains("book-desc-gallery.png"));
        assert!(!output.contains("book-desc-drawing.png"));
        assert!(!output.contains("chapter-desc-drawing.png"));
        assert!(!output.contains("unquoted-page-drawing.png"));
        assert_eq!(count(&f, "images").await?, 18);
        assert_eq!(command(&f, &config, root.path(), &["bookstack:cleanup-images", "-f", "-n"], "").await?.0, 0);
        for removed in [
            "unused",
            "nearby-drawing",
            "unquoted-nearby-drawing",
            "escaped-unquoted-nearby-drawing",
        ] {
            assert!(!folder.join(format!("{removed}.png")).exists(), "{removed}.png should be deleted");
        }
        let after_force: std::collections::BTreeSet<u64> = sqlx::query_scalar::<_, u32>(AssertSqlSafe(format!(
            "SELECT id FROM {images} ORDER BY id"
        )))
        .fetch_all(&f.pool)
        .await?
        .into_iter()
        .map(u64::from)
        .collect();
        let expected_after_force: std::collections::BTreeSet<u64> = [
            base_ids["current"],
            base_ids["history"],
            base_ids["book"],
            base_ids["shelf"],
            base_ids["user"],
            base_ids["system"],
            base_ids["book-desc-gallery"],
            drawings[0],
            drawings[1],
            drawings[2],
            drawings[4],
            drawings[5],
            drawings[6],
            drawings[8],
        ]
        .into_iter()
        .collect();
        assert_eq!(after_force, expected_after_force);
        assert!(folder.join("revision-drawing.png").is_file());
        assert!(folder.join("escaped-unquoted-rev-drawing.png").is_file());
        assert_eq!(command(&f, &config, root.path(), &["bookstack:cleanup-images", "-a", "-f", "-n"], "").await?.0, 0);
        assert!(!folder.join("history.png").exists());
        assert!(!folder.join("revision-drawing.png").exists());
        assert!(!folder.join("escaped-unquoted-rev-drawing.png").exists());
        for name in [
            "current",
            "book",
            "shelf",
            "user",
            "system",
            "book-desc-gallery",
            "current-drawing",
            "encoded-drawing",
            "book-desc-drawing",
            "chapter-desc-drawing",
            "unquoted-page-drawing",
        ] {
            assert!(folder.join(format!("{name}.png")).is_file(), "expected {name}.png to survive");
        }
        let after_all: std::collections::BTreeSet<u64> = sqlx::query_scalar::<_, u32>(AssertSqlSafe(format!(
            "SELECT id FROM {images} ORDER BY id"
        )))
        .fetch_all(&f.pool)
        .await?
        .into_iter()
        .map(u64::from)
        .collect();
        let expected_after_all: std::collections::BTreeSet<u64> = [
            base_ids["current"],
            base_ids["book"],
            base_ids["shelf"],
            base_ids["user"],
            base_ids["system"],
            base_ids["book-desc-gallery"],
            drawings[0],
            drawings[2],
            drawings[4],
            drawings[5],
            drawings[6],
        ]
        .into_iter()
        .collect();
        assert_eq!(after_all, expected_after_all);
        Ok(())
    }).await
}

#[tokio::test]
async fn image_cleanup_retries_remaining_rows_and_files_after_a_storage_failure() -> Result {
    live(|f| async move {
        let root = tempfile::tempdir()?;
        let config = config(&f, &[])?;
        let folder = root.path().join("public/uploads/images/gallery");
        let thumbs = folder.join("thumbs-150-150");
        std::fs::create_dir_all(&thumbs)?;
        for name in ["first.png", "second.png", "third.png"] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {} (name,path,url,type) VALUES (?,?,'','gallery')",
                f.table("images")
            )))
            .bind(name)
            .bind(format!("/uploads/images/gallery/{name}"))
            .execute(&f.pool)
            .await?;
            std::fs::write(folder.join(name), b"original")?;
            std::fs::write(thumbs.join(name), b"thumbnail")?;
        }
        let blocked = folder.join("second.png");
        let moved = root.path().join("temporary-backup");
        std::fs::rename(&blocked, &moved)?;
        std::fs::create_dir(&blocked)?;
        let args = ["bookstack:cleanup-images", "--force", "-n"];
        assert!(command(&f, &config, root.path(), &args, "").await.is_err());
        assert_eq!(count(&f, "images").await?, 2);
        assert!(!folder.join("first.png").exists());
        assert!(!thumbs.join("first.png").exists());
        assert!(folder.join("third.png").is_file());
        assert!(thumbs.join("third.png").is_file());
        std::fs::remove_dir(&blocked)?;
        std::fs::rename(&moved, &blocked)?;
        assert_eq!(command(&f, &config, root.path(), &args, "").await?.0, 0);
        assert_eq!(count(&f, "images").await?, 0);
        assert_eq!(std::fs::read_dir(&thumbs)?.count(), 0);
        assert_eq!(std::fs::read_dir(&folder)?.count(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn avatar_fetch_is_opt_in_per_run_and_replaces_the_old_files() -> Result {
    live(|f| async move {
        let root = tempfile::tempdir()?;
        let png = laravel_rust_image::Image::create(32, 32)?.to_png()?.into_bytes();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!(
            "http://{}/avatar?hash=${{hash}}&size=${{size}}&email=${{email}}",
            listener.local_addr()?
        );
        let mock = Router::new().route(
            "/avatar",
            get(move || async move { ([(header::CONTENT_TYPE, "image/png")], png) }),
        );
        let handle = tokio::spawn(async move { axum::serve(listener, mock).await });
        let config = config(
            &f,
            &[
                ("AVATAR_URL", &endpoint),
                ("OXSHELF_ALLOW_INTERNAL_SSR", "true"),
                ("ALLOWED_SSR_HOSTS", "*"),
            ],
        )?;
        let result = async {
            assert_eq!(
                command(
                    &f,
                    &config,
                    root.path(),
                    &["bookstack:refresh-avatar", "--users-without-avatars"],
                    ""
                )
                .await?
                .0,
                0
            );
            assert_eq!(count(&f, "images").await?, 0);
            let args = ["bookstack:refresh-avatar", "--id=1", "-f", "-n"];
            assert_eq!(command(&f, &config, root.path(), &args, "").await?.0, 0);
            let images = f.table("images");
            let query = format!("SELECT path FROM {images} WHERE type='user'");
            let old: String = sqlx::query_scalar(AssertSqlSafe(query.as_str()))
                .fetch_one(&f.pool)
                .await?;
            let old = root.path().join("public").join(old.trim_start_matches('/'));
            assert!(old.is_file());
            let saved = root.path().join("temporary-backup");
            std::fs::rename(&old, &saved)?;
            std::fs::create_dir(&old)?;
            let (code, out, err) = command(&f, &config, root.path(), &args, "").await?;
            assert_eq!(code, 0);
            assert!(out.contains("Updated avatar for user 1"));
            assert!(err.contains("Old avatar cleanup pending"));
            assert_eq!(count(&f, "images").await?, 2);
            let current: String = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT i.path FROM {images} i JOIN {} u ON u.image_id=i.id WHERE u.id=1",
                f.table("users")
            )))
            .fetch_one(&f.pool)
            .await?;
            let current = root.path().join("public").join(current.trim_start_matches('/'));
            assert_ne!(current, old);
            assert!(current.is_file());
            std::fs::remove_dir(&old)?;
            std::fs::rename(&saved, &old)?;
            assert_eq!(
                command(
                    &f,
                    &config,
                    root.path(),
                    &["bookstack:cleanup-images", "--force", "-n"],
                    ""
                )
                .await?
                .0,
                0
            );
            assert!(!old.exists());
            let old_thumb = old.with_file_name("thumbs-150-150").join(
                old.file_name()
                    .ok_or_else(|| io::Error::other("no old avatar filename"))?,
            );
            assert!(!old_thumb.exists());
            assert!(current.is_file());
            assert_eq!(count(&f, "images").await?, 1);
            Ok(())
        }
        .await;
        handle.abort();
        result
    })
    .await
}

fn module_zip(path: &Path, extra: Option<&str>, symlink: bool) -> Result {
    let mut zip = ZipWriter::new(std::fs::File::create(path)?);
    let options = SimpleFileOptions::default();
    zip.start_file("module/bookstack-module.json", options)?;
    zip.write_all(br#"{"name":"Sample Module","description":"Example","version":"v1.2.3"}"#)?;
    if symlink {
        zip.add_symlink("module/link", "elsewhere", options)?;
    }
    if let Some(extra) = extra {
        zip.start_file(extra, options)?;
        zip.write_all(b"fixture")?;
    }
    zip.finish()?;
    Ok(())
}

#[tokio::test]
async fn module_install_rejects_bad_entries_and_never_uses_symlink_directories() -> Result {
    live(|f| async move {
        let root = tempfile::tempdir()?;
        let config = config(&f, &[("APP_THEME", "custom")])?;
        let archive = root.path().join("fixture.zip");
        let args = ["bookstack:install-module", "fixture.zip", "-n"];
        for (extra, symlink) in [
            (Some("module/../escape"), false),
            (Some("module\\escape"), false),
            (None, true),
        ] {
            module_zip(&archive, extra, symlink)?;
            assert!(command(&f, &config, root.path(), &args, "").await.is_err());
            assert!(!root.path().join("themes").exists());
        }
        module_zip(&archive, Some("module/functions.php"), false)?;
        let outside = tempfile::tempdir()?;
        std::os::unix::fs::symlink(outside.path(), root.path().join("themes"))?;
        assert!(command(&f, &config, root.path(), &args, "").await.is_err());
        assert_eq!(std::fs::read_dir(outside.path())?.count(), 0);
        std::fs::remove_file(root.path().join("themes"))?;
        let (code, _, warning) = command(&f, &config, root.path(), &args, "").await?;
        assert_eq!(code, 0);
        assert!(warning.contains("PHP-only"));
        let modules = root.path().join("themes/custom/modules");
        let installed = modules.join("sample-module");
        assert!(installed.join("functions.php").is_file());
        assert!(command(&f, &config, root.path(), &args, "").await.is_err());
        module_zip(&archive, Some("module/head/example.html"), false)?;
        assert_eq!(
            command(
                &f,
                &config,
                root.path(),
                &["bookstack:install-module", "fixture.zip", "-n", "--replace"],
                ""
            )
            .await?
            .0,
            0
        );
        assert!(!installed.join("functions.php").exists());
        assert!(installed.join("head/example.html").is_file());
        assert_eq!(
            command(
                &f,
                &config,
                root.path(),
                &["bookstack:install-module", "fixture.zip", "-n", "--alongside"],
                ""
            )
            .await?
            .0,
            0
        );
        assert_eq!(std::fs::read_dir(modules)?.count(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn upgrade_dry_run_audits_mfa_and_apply_seeds_mcp_only_once() -> Result {
    live_bookstack(|f| async move {
        let root = tempfile::tempdir()?;
        let config = config(&f, &[("STORAGE_TYPE", "local_secure_restricted"), ("APP_THEME", "custom"), ("APP_KEY", KEY)])?;
        std::fs::create_dir_all(root.path().join("themes/custom"))?;
        std::fs::create_dir_all(root.path().join("storage/uploads/images"))?;
        std::fs::write(root.path().join("themes/custom/functions.php"), "<?php")?;
        let mfa = f.table("mfa_values");
        let app_key = config.app_key().ok_or_else(|| io::Error::other("no fixture key"))?;
        let v1 = AppKeyEncrypter::new(app_key).encrypt_totp_v1(1, &TotpRecord::new("JBSWY3DPEHPK3PXP", None)?)?;
        for (method, value) in [("totp", LEGACY), ("totp", v1.as_str()), ("backup_codes", "unreadable fixture")] {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {mfa} (user_id,method,value) VALUES (1,?,?)")))
                .bind(method).bind(value).execute(&f.pool).await?;
        }
        let permissions = f.table("role_permissions");
        let pivot = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!("INSERT IGNORE INTO {pivot} (role_id,permission_id) SELECT 1,id FROM {permissions} WHERE name='access-api'")))
            .execute(&f.pool).await?;
        let (code, body, warn) = command(&f, &config, root.path(), &["oxshelf:migrate-from-bookstack", "--json"], "").await?;
        assert_eq!(code, 0);
        assert!(warn.contains("could not be verified"));
        let report: Value = serde_json::from_str(&body)?;
        assert_eq!(report["baseline"]["table_count"], 41);
        assert_eq!(report["baseline"]["migration_count"], 103);
        assert_eq!(report["baseline"]["compatible"], true);
        assert_eq!(report["mfa_values"]["legacy_rows"], 2);
        assert_eq!(report["mfa_values"]["v1_rows"], 1);
        assert_eq!(report["mfa_values"]["unreadable_rows"], 1);
        assert_eq!(report["mfa_values"]["all_legacy_decryptable"], false);
        assert_eq!(report["mfa_values"]["app_key_configured"], true);
        assert!(!body.contains("unreadable fixture") && !body.contains(KEY) && !body.contains(LEGACY));
        assert_eq!(report["oxshelf_migrations"]["ledger_present"], false);
        assert_eq!(report["oxshelf_migrations"]["access_mcp_seed_roles"][0]["id"], 1);
        assert_eq!(report["storage"]["restricted_directory_ready"], true);
        assert!(report["theme_preflight"]["blockers"].as_i64().is_some_and(|count| count > 0));
        assert!(count(&f, "oxshelf_migrations").await.is_err());
        assert_eq!(count(&f, "mfa_values").await?, 3);

        let (_, applied, _) = command(&f, &config, root.path(), &["oxshelf:migrate-from-bookstack", "--apply", "--json", "--rebuild-indexes"], "").await?;
        let report: Value = serde_json::from_str(&applied)?;
        assert_eq!(report["oxshelf_migrations"]["ledger_present"], true);
        assert_eq!(report["oxshelf_migrations"]["pending"], json!([]));
        assert!(f.repo.user_context(1).await?.has(Permission::AccessMcp));
        sqlx::query(AssertSqlSafe(format!("DELETE p FROM {pivot} p JOIN {permissions} r ON r.id=p.permission_id WHERE r.name='access-mcp'")))
            .execute(&f.pool).await?;
        assert_eq!(command(&f, &config, root.path(), &["oxshelf:migrate-from-bookstack", "--apply"], "").await?.0, 0);
        let granted: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {pivot} p JOIN {permissions} r ON r.id=p.permission_id WHERE r.name='access-mcp'"))).fetch_one(&f.pool).await?;
        assert_eq!(granted, 0);
        assert_eq!(count(&f, "migrations").await?, 103);
        assert_eq!(count(&f, "mfa_values").await?, 3);
        Ok(())
    }).await
}

#[test]
fn config_and_cli_help_document_engine_scope_and_all_commands() -> Result {
    for (driver, kind) in [
        ("pgsql", oxshelf_core::db::DbKind::Postgres),
        ("sqlite", oxshelf_core::db::DbKind::Sqlite),
    ] {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("DB_CONNECTION", driver)])?;
        assert_eq!(config.database().kind(), kind);
    }
    assert!(matches!(
        OxShelfConfig::from_pairs([("DB_CONNECTION", "unknown")]),
        Err(oxshelf_core::config::ConfigError::DatabaseDriver)
    ));
    let defaults = OxShelfConfig::from_pairs([("APP_ENV", "local")])?;
    assert_eq!(defaults.allow_robots(), None);
    assert_eq!(
        defaults.avatar_url(),
        Some("https://www.gravatar.com/avatar/${hash}?s=${size}&d=identicon")
    );
    for disabled in ["", "false", "(false)"] {
        assert_eq!(
            OxShelfConfig::from_pairs([("APP_ENV", "local"), ("AVATAR_URL", disabled)])?.avatar_url(),
            None
        );
    }
    let mut help = Vec::new();
    cli::help(&mut help)?;
    let help = String::from_utf8(help)?;
    assert_eq!(help.matches("  bookstack:").count(), 16);
    assert!(help.contains("oxshelf:migrate-from-bookstack"));
    Ok(())
}

#[tokio::test]
async fn clear_commands_wait_for_domain_lock_mysql_or_mariadb() -> Result {
    use oxshelf_core::{db::DbPool, schema::TablePrefix};

    live(|f| async move {
        f.install_oxshelf().await?;
        let config = config(&f, &[])?;
        let prefix = TablePrefix::new(config.table_prefix().as_str())?;
        let temp = tempfile::tempdir()?;
        let root = temp.path();

        exec(
            &f,
            format!(
                "INSERT INTO {} (type,detail,user_id,loggable_id,loggable_type,ip) VALUES ('page_create','',1,1,'page','127.0.0.1')",
                f.table("activities")
            ),
        )
        .await?;
        exec(
            &f,
            format!(
                "INSERT INTO {} (user_id,viewable_id,viewable_type,views) VALUES (1,1,'page',1)",
                f.table("views")
            ),
        )
        .await?;
        exec(
            &f,
            format!(
                "INSERT INTO {} (page_id,name,html,text,slug,book_slug,type,markdown,revision_number) VALUES
                 (1,'page','','','page','book','version','',1)",
                f.table("page_revisions")
            ),
        )
        .await?;

        let worker_mysql = sqlx::mysql::MySqlPoolOptions::new()
            .max_connections(1)
            .connect_with((*f.pool.connect_options()).clone())
            .await?;
        let worker_pool = DbPool::from(worker_mysql.clone());
        let holder_pool = DbPool::from(f.pool.clone());

        for (cmd, table) in [
            ("bookstack:clear-activity", "activities"),
            ("bookstack:clear-views", "views"),
            ("bookstack:clear-revisions", "page_revisions"),
        ] {
            let worker_conn_id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
                .fetch_one(&worker_mysql)
                .await?;
            let mut lock = holder_pool.begin_domain(&prefix).await?;
            let args = vec![cmd.to_owned()];
            let mut out = Vec::new();
            let mut err = Vec::new();
            let mut input: &[u8] = b"";
            let mut clear_fut = Box::pin(cli::run(
                &args,
                &config,
                root,
                Some(&worker_pool),
                &mut input,
                &mut out,
                &mut err,
            ));

            let mut waited_on_lock = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                let waiting: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(
                    "SELECT COUNT(*) FROM information_schema.processlist \
                     WHERE ID = ? AND STATE = 'User lock'",
                ))
                .bind(worker_conn_id)
                .fetch_one(&mut *lock)
                .await?;
                if waiting > 0 {
                    waited_on_lock = true;
                    break;
                }
                tokio::select! {
                    res = &mut clear_fut => {
                        return Err(format!("{cmd} finished before waiting on the domain lock: {res:?}").into());
                    }
                    () = tokio::time::sleep(Duration::from_millis(15)) => {}
                }
            }
            assert!(waited_on_lock, "{cmd} did not wait on the domain lock");
            let still_present: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {}",
                f.table(table)
            )))
            .fetch_one(&mut *lock)
            .await?;
            assert_eq!(still_present, 1, "{cmd} mutated {table} while lock was held");

            lock.commit().await?;
            let code = clear_fut
                .await
                .map_err(|error| io::Error::other(error.to_string()))?;
            assert_eq!(code, 0, "{cmd} stderr: {}", String::from_utf8_lossy(&err));
            assert_eq!(count(&f, table).await?, 0, "{cmd} did not clear {table}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn clear_commands_wait_for_domain_lock_postgres() -> Result {
    use oxshelf_core::{
        db::{DbKind, DbPool, query, query_scalar},
        schema::{self, TablePrefix},
    };

    let require_pg = std::env::var_os("CI").is_some()
        || std::env::var_os("OXSHELF_REQUIRE_POSTGRES_TESTS").as_deref() == Some("1".as_ref());
    let pg_url = match std::env::var("TEST_POSTGRES_URL") {
        Ok(url) if !url.trim().is_empty() => url,
        _ if require_pg => {
            return Err(
                "TEST_POSTGRES_URL is required in CI or when OXSHELF_REQUIRE_POSTGRES_TESTS=1".into(),
            );
        }
        _ => return Ok(()),
    };

    let suffix: u64 = rand::random();
    let pg_schema = format!("m7c_{suffix:016x}");
    let mut isolated_url = url::Url::parse(&pg_url)?;
    isolated_url
        .query_pairs_mut()
        .append_pair("options[search_path]", &pg_schema);

    let admin_pg = DbPool::connect(DbKind::Postgres, &pg_url, 2).await?;
    query(AssertSqlSafe(format!("CREATE SCHEMA {pg_schema}")))
        .execute(&admin_pg)
        .await?;

    let test_result: Result = async {
        let holder_pool = DbPool::connect(DbKind::Postgres, isolated_url.as_str(), 2).await?;
        let worker_pool = DbPool::connect(DbKind::Postgres, isolated_url.as_str(), 1).await?;
        let prefix = TablePrefix::new("clr_")?;
        schema::migrate_db(&holder_pool, &prefix).await?;

        let config = OxShelfConfig::from_pairs([
            ("DB_CONNECTION", "pgsql"),
            ("DB_TABLE_PREFIX", prefix.as_str()),
            ("APP_URL", "https://wiki.example.test"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
        ])?;
        let temp = tempfile::tempdir()?;
        let root = temp.path();

        let tbl = |name: &str| prefix.quoted_table(DbKind::Postgres, name);
        query(AssertSqlSafe(format!(
            "INSERT INTO {} (type,detail,user_id,loggable_id,loggable_type,ip) VALUES ('page_create','',1,1,'page','127.0.0.1')",
            tbl("activities")
        )))
        .execute(&holder_pool)
        .await?;
        query(AssertSqlSafe(format!(
            "INSERT INTO {} (user_id,viewable_id,viewable_type,views) VALUES (1,1,'page',1)",
            tbl("views")
        )))
        .execute(&holder_pool)
        .await?;
        query(AssertSqlSafe(format!(
            "INSERT INTO {} (page_id,name,html,text,slug,book_slug,type,markdown,revision_number) VALUES
             (1,'page','','','page','book','version','',1)",
            tbl("page_revisions")
        )))
        .execute(&holder_pool)
        .await?;

        let worker_pid: i32 = query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&worker_pool)
            .await?;

        for (cmd, table) in [
            ("bookstack:clear-activity", "activities"),
            ("bookstack:clear-views", "views"),
            ("bookstack:clear-revisions", "page_revisions"),
        ] {
            let mut lock = holder_pool.begin_domain(&prefix).await?;
            let args = vec![cmd.to_owned()];
            let mut out = Vec::new();
            let mut err = Vec::new();
            let mut input: &[u8] = b"";
            let mut clear_fut = Box::pin(cli::run(
                &args,
                &config,
                root,
                Some(&worker_pool),
                &mut input,
                &mut out,
                &mut err,
            ));

            let mut waited_on_lock = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                let waiting: i64 = query_scalar(
                    "SELECT COUNT(*) FROM pg_locks WHERE pid = ? AND locktype = 'advisory' AND NOT granted",
                )
                .bind(worker_pid)
                .fetch_one(&mut *lock)
                .await?;
                if waiting > 0 {
                    waited_on_lock = true;
                    break;
                }
                tokio::select! {
                    res = &mut clear_fut => {
                        return Err(format!("{cmd} finished before waiting on the Postgres domain lock: {res:?}").into());
                    }
                    () = tokio::time::sleep(Duration::from_millis(15)) => {}
                }
            }
            assert!(waited_on_lock, "{cmd} did not wait on the Postgres domain lock");
            let still_present: i64 = query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {}",
                tbl(table)
            )))
            .fetch_one(&mut *lock)
            .await?;
            assert_eq!(still_present, 1, "{cmd} mutated {table} while lock was held");

            lock.commit().await?;
            let code = clear_fut
                .await
                .map_err(|error| io::Error::other(error.to_string()))?;
            assert_eq!(code, 0, "{cmd} stderr: {}", String::from_utf8_lossy(&err));
            let remaining: i64 = query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {}",
                tbl(table)
            )))
            .fetch_one(&holder_pool)
            .await?;
            assert_eq!(remaining, 0, "{cmd} did not clear {table}");
        }
        Ok(())
    }
    .await;

    let _ = query(AssertSqlSafe(format!(
        "DROP SCHEMA IF EXISTS {pg_schema} CASCADE"
    )))
    .execute(&admin_pg)
    .await;
    test_result
}
