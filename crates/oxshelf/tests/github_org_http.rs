//! Organization-gated GitHub sign-in and operator recovery against the in-process fake.

use super::*;
use oxshelf_cache::SessionStore;
use std::sync::atomic::{AtomicBool, AtomicU64};

const DOCS_ORG: &str = "/user/memberships/orgs/acme-docs";
const LABS_ORG: &str = "/user/memberships/orgs/acme-labs";
const PRIMARY_EMAILS: &str = "/user/emails?per_page=100";
const TEST_GITHUB_ID: u64 = 9007199254740993;

fn github_gate_env() -> Vec<(&'static str, String)> {
    vec![
        ("GITHUB_APP_ID", "github-test-id".into()),
        ("GITHUB_APP_SECRET", "github-test-secret".into()),
        (
            "GITHUB_ALLOWED_ORGS",
            "Acme-Docs:1000001,acme-labs:1000002".into(),
        ),
        ("GITHUB_AUTO_REGISTER", "true".into()),
        ("GITHUB_AUTO_CONFIRM_EMAIL", "true".into()),
    ]
}

fn github_gate_mock() -> Arc<MockSocialState> {
    let mock = MockSocialState::new();
    mock.set_profile(
        "github",
        MockSocialProfile {
            id: TEST_GITHUB_ID.to_string(),
            name: Some("Jane Van Placeholder".into()),
            email: Some("jane@example.test".into()),
            email_verified: None,
        },
    );
    mock.github_gate
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            PRIMARY_EMAILS.into(),
            (
                StatusCode::OK,
                r#"[{"email":"jane@example.test","primary":true,"verified":true}]"#.into(),
                Duration::ZERO,
            ),
        );
    mock
}

fn github_membership(login: &str, id: u64, state: &str, role: &str) -> String {
    json!({"state": state, "role": role, "organization": {"login":login,"id":id},
        "user":{"id":TEST_GITHUB_ID}})
    .to_string()
}

async fn github_callback(client: &mut Client<'_>, start: &str) -> Result<(Reply, String)> {
    let authorize = client.get(start).await?;
    let query = parse_query_params(authorize.location()?)?;
    assert_eq!(
        query.get("scope").map(String::as_str),
        Some("user:email,read:org")
    );
    let state = query.get("state").ok_or("state missing")?;
    let path = format!("/login/service/github/callback?code=github-test-code&state={state}");
    Ok((client.get(&path).await?, path))
}

#[tokio::test]
async fn github_gate_checks_order_identity_and_owned_email_before_registration() -> Result<()> {
    live(|fixture| async move {
        capture_github_logs();
        let mock = github_gate_mock();
        mock.github_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                LABS_ORG.into(),
                (
                    StatusCode::OK,
                    github_membership("ACME-LABS", 1000002, "active", "admin"),
                    Duration::ZERO,
                ),
            );
        SettingsRepo::new(&fixture.repo)
            .set("registration-restrict", &json!("example.test"))
            .await?;
        let server = Server::start(&fixture, github_gate_env(), None, Some(mock.clone())).await?;
        let mut client = server.client();
        let (reply, path) = github_callback(&mut client, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/");
        let account = SocialAccountRepo::new(&fixture.repo)
            .find_by_driver_id("github", &TEST_GITHUB_ID.to_string())
            .await?
            .ok_or("no linked user")?;
        let user = fixture
            .repo
            .session_candidate(account.user_id)
            .await?
            .ok_or("no account")?;
        assert_eq!(user.user().email, "jane@example.test");
        assert!(user.user().email_confirmed);
        let observed = mock.observed.lock().unwrap().clone();
        assert_eq!(
            observed
                .iter()
                .filter(|e| e.starts_with("/user/"))
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [DOCS_ORG, LABS_ORG, PRIMARY_EMAILS]
        );
        let replay = client.get(&path).await?;
        assert_eq!(replay.location()?, "/login");
        assert_eq!(*mock.observed.lock().unwrap(), observed);
        for reply in [reply, replay, client.get("/login").await?] {
            assert!(!reply.text.contains(GITHUB_TEST_TOKEN));
            assert!(!format!("{:?}", reply.headers).contains(GITHUB_TEST_TOKEN));
        }
        for file in std::fs::read_dir(server.sessions_dir.path())? {
            assert!(!String::from_utf8_lossy(&std::fs::read(file?.path())?).contains(GITHUB_TEST_TOKEN));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_gate_refuses_ambiguous_responses_and_stops_after_first_active_member() -> Result<()> {
    live(|fixture| async move {
        capture_github_logs();
        let mock = github_gate_mock();
        let server = Server::start(&fixture, github_gate_env(), None, Some(mock.clone())).await?;
        for (status, body, expected) in [
            (StatusCode::NOT_FOUND, String::new(), "is not a member"),
            (
                StatusCode::OK,
                github_membership("acme-docs", 1000001, "pending", "member"),
                "is still pending",
            ),
            (
                StatusCode::OK,
                github_membership("acme-docs", 1000001, "active", "billing_manager"),
                "didn&#39;t confirm",
            ),
            (StatusCode::OK, "{bad-json".into(), "didn&#39;t confirm"),
            (
                StatusCode::UNAUTHORIZED,
                GITHUB_TEST_TOKEN.into(),
                "didn&#39;t confirm",
            ),
            (
                StatusCode::FORBIDDEN,
                r#"{"message":"API rate limit exceeded"}"#.into(),
                "didn&#39;t confirm",
            ),
            (
                StatusCode::FORBIDDEN,
                r#"{"message":"Organization SAML SSO required"}"#.into(),
                "didn&#39;t confirm",
            ),
            (StatusCode::NO_CONTENT, String::new(), "didn&#39;t confirm"),
            (StatusCode::MOVED_PERMANENTLY, String::new(), "didn&#39;t confirm"),
            (StatusCode::TOO_MANY_REQUESTS, String::new(), "didn&#39;t confirm"),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                String::new(),
                "didn&#39;t confirm",
            ),
            (StatusCode::BAD_GATEWAY, String::new(), "didn&#39;t confirm"),
        ] {
            mock.github_gate
                .lock()
                .unwrap()
                .insert(DOCS_ORG.into(), (status, body, Duration::ZERO));
            let mut client = server.client();
            let (reply, _) = github_callback(&mut client, "/login/service/github").await?;
            assert_eq!(reply.location()?, "/login");
            let page = client.get("/login").await?;
            assert!(
                page.text
                    .replace("&amp;#39;", "&#39;")
                    .replace("'", "&#39;")
                    .contains(expected),
                "{status}: {expected}"
            );
            assert!(!page.text.contains(GITHUB_TEST_TOKEN));
        }
        assert!(
            SocialAccountRepo::new(&fixture.repo)
                .find_by_driver_id("github", &TEST_GITHUB_ID.to_string())
                .await?
                .is_none()
        );
        mock.observed.lock().unwrap().clear();
        mock.github_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                DOCS_ORG.into(),
                (
                    StatusCode::OK,
                    github_membership("acme-docs", 1000001, "active", "member"),
                    Duration::ZERO,
                ),
            );
        let (reply, _) = github_callback(&mut server.client(), "/login/service/github").await?;
        assert_eq!(reply.location()?, "/");
        assert!(mock.saw(DOCS_ORG));
        assert!(!mock.saw(LABS_ORG));
        assert!(!GITHUB_LOGS.leaked.load(Ordering::Relaxed));
        assert_no_session_credential(&server, GITHUB_TEST_TOKEN)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_closes_password_and_registration_routes_before_csrf() -> Result<()> {
    live(|fixture| async move {
        let mut env = github_gate_env();
        env.extend([
            ("GITHUB_LOGIN_ONLY", "true".into()),
            ("APP_KEY", FIXTURE_KEY.into()),
            ("AUTH_AUTO_INITIATE", "true".into()),
        ]);
        let server = Server::start(&fixture, env, None, None).await?;
        let mut client = server.client();
        assert_eq!(client.get("/login").await?.location()?, "/login/service/github");
        let login = client.get("/login?prevent_auto_init=true").await?;
        login.status(200);
        let csrf = login.token()?.to_owned();
        assert!(login.text.contains("github_only"));
        for path in [
            "/register",
            "/reg%69ster/",
            "/register/service/github",
            "/password/email",
            "/password/reset",
            "/password/reset/test-token",
            "/register/invite/test-token",
        ] {
            for token in [None, Some(csrf.as_str())] {
                client.request(Method::GET, path, None, token).await?.status(404);
                client.request(Method::HEAD, path, None, token).await?.status(404);
                client
                    .request(
                        Method::POST,
                        path,
                        Some(("application/x-www-form-urlencoded", "_method=DELETE".into())),
                        token,
                    )
                    .await?
                    .status(404);
                client.request(Method::POST, path, None, token).await?.status(404);
            }
        }
        client
            .request(Method::POST, "/login", None, None)
            .await?
            .status(404);
        client
            .post_form("/login", &[("_token", &csrf), ("_method", "PUT")])
            .await?
            .status(404);
        assert!(server.mail.take()?.is_empty());
        assert!(
            client
                .get("/login/code")
                .await?
                .text
                .contains("Sign in with a code")
        );
        assert_eq!(
            client
                .post_form("/logout", &[("_token", &csrf)])
                .await?
                .location()?,
            "/login?prevent_auto_init=true"
        );
        Ok(())
    })
    .await
}

fn github_only_env() -> Vec<(&'static str, String)> {
    let mut env = github_gate_env();
    env.extend([
        ("GITHUB_LOGIN_ONLY", "true".into()),
        ("APP_KEY", FIXTURE_KEY.into()),
        ("GITHUB_ORG_RECHECK_MINUTES", "5".into()),
    ]);
    env
}

fn github_cli_config(fixture: &Fixture, mut env: Vec<(&str, String)>) -> Result<OxShelfConfig> {
    let table = fixture.table("users");
    env.extend([
        ("APP_URL", "https://wiki.example.test".into()),
        (
            "DB_TABLE_PREFIX",
            table.trim_matches('`').trim_end_matches("users").into(),
        ),
        ("BCRYPT_ROUNDS", "4".into()),
    ]);
    Ok(OxShelfConfig::from_pairs(env)?)
}

async fn github_cli(fixture: &Fixture, config: &OxShelfConfig, args: &[&str]) -> Result<String> {
    let args = args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let pool = oxshelf_core::db::DbPool::from(fixture.pool.clone());
    let root = tempfile::tempdir()?;
    let result = oxshelf::cli::run(
        &args,
        config,
        root.path(),
        Some(&pool),
        &mut &b""[..],
        &mut out,
        &mut err,
    )
    .await?;
    assert_eq!(result, 0, "CLI stderr: {}", String::from_utf8_lossy(&err));
    Ok(String::from_utf8(out)?)
}

fn extract_code(output: &str) -> Result<&str> {
    let code = output.lines().nth(1).ok_or("missing sign-in code")?;
    assert_eq!(code.len(), 92);
    Ok(code)
}

fn session_store(server: &Server) -> FileSessions {
    FileSessions::new(server.sessions_dir.path(), Duration::from_secs(3600))
}

fn checked_mock() -> Arc<MockSocialState> {
    let mock = github_gate_mock();
    mock.github_gate
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            DOCS_ORG.into(),
            (
                StatusCode::OK,
                github_membership("acme-docs", 1000001, "active", "member"),
                Duration::ZERO,
            ),
        );
    mock
}

async fn link_fixture_admin(fixture: &Fixture) -> Result<()> {
    let admin = fixture.repo.user_context(1).await?;
    SocialAccountRepo::new(&fixture.repo)
        .attach(&admin, 1, "github", &TEST_GITHUB_ID.to_string())
        .await?;
    Ok(())
}

async fn github_account_exists(fixture: &Fixture) -> Result<bool> {
    Ok(SocialAccountRepo::new(&fixture.repo)
        .find_by_driver_id("github", &TEST_GITHUB_ID.to_string())
        .await?
        .is_some())
}

fn assert_no_credential(reply: &Reply, credential: &str) {
    assert!(!reply.text.contains(credential));
    assert!(
        reply
            .headers
            .values()
            .all(|value| !value.to_str().is_ok_and(|value| value.contains(credential)))
    );
}

fn assert_no_session_credential(server: &Server, credential: &str) -> Result<()> {
    for entry in std::fs::read_dir(server.sessions_dir.path())? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            assert!(!String::from_utf8_lossy(&std::fs::read(entry.path())?).contains(credential));
        }
    }
    Ok(())
}

struct GithubLogProbe {
    leaked: AtomicBool,
    refusals: Mutex<Vec<String>>,
}

static GITHUB_LOGS: GithubLogProbe = GithubLogProbe {
    leaked: AtomicBool::new(false),
    refusals: Mutex::new(Vec::new()),
};

impl log::Log for GithubLogProbe {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let message = record.args().to_string();
        if message.contains(GITHUB_TEST_TOKEN) {
            self.leaked.store(true, Ordering::Relaxed);
        }
        if record.level() == log::Level::Warn && message.starts_with("github;") {
            self.refusals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(message);
        }
    }

    fn flush(&self) {}
}

fn capture_github_logs() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        assert!(log::set_logger(&GITHUB_LOGS).is_ok(), "install capturing logger");
        log::set_max_level(log::LevelFilter::Trace);
    });
}

#[tokio::test]
async fn github_gate_refuses_linking_and_existing_accounts_with_audit_and_no_token_leak() -> Result<()> {
    live(|fixture| async move {
        capture_github_logs();
        let mock = github_gate_mock();
        let server = Server::start(&fixture, github_gate_env(), None, Some(mock.clone())).await?;
        let mut signed_in = server.client();
        signed_in
            .login_standard(ADMIN_EMAIL, ADMIN_PASS)
            .await?
            .status(302);
        let (reply, _) = github_callback(&mut signed_in, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/my-account/auth#social_accounts");
        assert_no_credential(&reply, GITHUB_TEST_TOKEN);
        assert!(!github_account_exists(&fixture).await?);
        let account = signed_in.get("/my-account/auth").await?;
        account.status(200);
        assert!(
            account.text.contains("is not a member"),
            "a refused link must show its reason on the account page"
        );

        link_fixture_admin(&fixture).await?;
        let mut guest = server.client();
        let (reply, _) = github_callback(&mut guest, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/login");
        assert_no_credential(&reply, GITHUB_TEST_TOKEN);
        assert_eq!(guest.get("/my-account/auth").await?.location()?, "/login");
        assert!(github_account_exists(&fixture).await?);
        let acts = fixture.table("activities");
        let actors: Vec<(i32, String)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT user_id,detail FROM {acts} WHERE type='auth_login_refused' ORDER BY id"
        )))
        .fetch_all(&fixture.pool)
        .await?;
        let detail = format!("github; ({TEST_GITHUB_ID}) gh-login; not_member");
        assert_eq!(
            actors,
            [
                (
                    i32::try_from(fixture.repo.public_user().await?.id())?,
                    detail.clone()
                ),
                (1, detail.clone())
            ]
        );
        assert!(GITHUB_LOGS.refusals.lock().unwrap().contains(&detail));
        assert!(!GITHUB_LOGS.leaked.load(Ordering::Relaxed));
        assert_no_session_credential(&server, GITHUB_TEST_TOKEN)?;
        assert!(!mock.saw(PRIMARY_EMAILS));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_gate_preserves_auto_register_setting_and_validates_email_for_explicit_registration()
-> Result<()> {
    live(|fixture| async move {
        capture_github_logs();
        let mock = checked_mock();
        SettingsRepo::new(&fixture.repo)
            .set("registration-enabled", &json!(true))
            .await?;
        let mut env = github_gate_env();
        env.retain(|(key, _)| *key != "GITHUB_AUTO_REGISTER");
        let server = Server::start(&fixture, env, None, Some(mock.clone())).await?;
        let (reply, _) = github_callback(&mut server.client(), "/login/service/github").await?;
        assert_eq!(reply.location()?, "/login");
        assert!(!mock.saw(PRIMARY_EMAILS));
        assert!(!github_account_exists(&fixture).await?);

        let good = json!({"email":"jane@example.test","primary":true,"verified":true});
        let secondary = json!({"email":"secondary@example.test","primary":false,"verified":true});
        let mut full_page = vec![secondary.clone(); 99];
        full_page.push(good.clone());
        for body in [
            json!([]),
            json!([{"email":"jane@example.test","primary":true,"verified":false}, secondary]),
            json!([good.clone(), good.clone()]),
            json!(full_page),
            json!([{"email":"other@example.test","primary":true,"verified":true}]),
        ] {
            mock.github_gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    PRIMARY_EMAILS.into(),
                    (StatusCode::OK, body.to_string(), Duration::ZERO),
                );
            let mut client = server.client();
            let (reply, _) = github_callback(&mut client, "/register/service/github").await?;
            assert_eq!(reply.location()?, "/login");
            let page = client.get("/login").await?;
            assert!(page.text.contains("needs exactly one primary email address"));
            assert_no_credential(&page, GITHUB_TEST_TOKEN);
            assert!(!github_account_exists(&fixture).await?);
        }

        mock.github_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                PRIMARY_EMAILS.into(),
                (StatusCode::OK, json!([good]).to_string(), Duration::ZERO),
            );
        let settings = SettingsRepo::new(&fixture.repo);
        settings
            .set("registration-restrict", &json!("denied.example.test"))
            .await?;
        let (reply, _) = github_callback(&mut server.client(), "/register/service/github").await?;
        assert_eq!(reply.location()?, "/login");
        assert!(!github_account_exists(&fixture).await?);
        settings
            .set("registration-restrict", &json!("example.test"))
            .await?;
        let (reply, _) = github_callback(&mut server.client(), "/register/service/github").await?;
        assert_eq!(reply.location()?, "/");
        assert!(github_account_exists(&fixture).await?);
        assert!(!GITHUB_LOGS.leaked.load(Ordering::Relaxed));
        assert_no_session_credential(&server, GITHUB_TEST_TOKEN)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_gate_rejects_bad_state_and_driver_and_uses_one_membership_deadline() -> Result<()> {
    live(|fixture| async move {
        capture_github_logs();
        let mock = checked_mock();
        let delay = Duration::from_millis(350);
        mock.github_gate.lock().unwrap().extend([
            (DOCS_ORG.into(), (StatusCode::NOT_FOUND, String::new(), delay)),
            (
                LABS_ORG.into(),
                (
                    StatusCode::OK,
                    github_membership("acme-labs", 1000002, "active", "member"),
                    delay,
                ),
            ),
        ]);
        let mut env = github_gate_env();
        env.extend([
            ("GOOGLE_APP_ID", "google-test-id".into()),
            ("GOOGLE_APP_SECRET", "google-test-secret".into()),
        ]);
        let server = Server::start_with(&fixture, env, None, Some(mock.clone()), |app| {
            app.with_github_check_deadline(Duration::from_millis(600))
        })
        .await?;
        for (driver, use_valid_state) in [("github", false), ("google", true)] {
            let mut client = server.client();
            let start = client.get("/login/service/github").await?;
            let query = parse_query_params(start.location()?)?;
            let state = if use_valid_state {
                &query["state"]
            } else {
                "wrong-state"
            };
            let response = client
                .get(&format!(
                    "/login/service/{driver}/callback?state={state}&code=unused"
                ))
                .await?;
            assert_eq!(response.location()?, "/login");
        }
        assert!(!mock.saw("github:pkce"));
        assert!(!mock.saw(DOCS_ORG));
        assert!(!github_account_exists(&fixture).await?);
        let mut client = server.client();
        let (reply, _) = github_callback(&mut client, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/login");
        assert!(mock.saw(DOCS_ORG));
        assert!(mock.saw(LABS_ORG));
        assert!(!mock.saw(PRIMARY_EMAILS));
        let page = client.get("/login").await?;
        assert!(page.text.contains("confirm your organization membership"));
        assert!(!github_account_exists(&fixture).await?);
        assert!(!GITHUB_LOGS.leaked.load(Ordering::Relaxed));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_refuses_stale_registration_and_suppresses_auto_initiation_on_refusal() -> Result<()> {
    live(|fixture| async move {
        let mock = github_gate_mock();
        SettingsRepo::new(&fixture.repo)
            .set("registration-enabled", &json!(true))
            .await?;
        let standard = Server::start(&fixture, github_gate_env(), None, Some(mock.clone())).await?;
        let mut prior = standard.client();
        let start = prior.get("/register/service/github").await?;
        let state = parse_query_params(start.location()?)?
            .remove("state")
            .ok_or("no state")?;
        let id = prior.session_id()?;
        let bytes = session_store(&standard).read(id)?.ok_or("no session")?;

        let mut env = github_only_env();
        env.push(("AUTH_AUTO_INITIATE", "true".into()));
        let server = Server::start(&fixture, env, None, Some(mock.clone())).await?;
        session_store(&server).write(id, &bytes)?;
        let mut client = server.client();
        client.cookie = prior.cookie.clone();
        client
            .get(&format!(
                "/login/service/github/callback?state={state}&code=unused"
            ))
            .await?
            .status(404);
        assert!(!mock.saw(DOCS_ORG));
        assert!(!github_account_exists(&fixture).await?);
        let (reply, _) = github_callback(&mut client, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/login");
        let login = client.get("/login").await?;
        login.status(200);
        let props = crate::inertia_test::parse_props(&login.text).ok_or("missing login props")?;
        assert_eq!(props["github_only"], true);
        assert!(
            props["flash"]["error"]
                .as_str()
                .is_some_and(|s| s.contains("is not a member"))
        );
        assert_eq!(client.get("/login").await?.location()?, "/login/service/github");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_sign_in_code_is_single_use_across_sessions_and_expires_at_the_boundary() -> Result<()> {
    live(|fixture| async move {
        let clock = Arc::new(AtomicU64::new(u64::try_from(now_unix())?));
        let settings = SettingsRepo::new(&fixture.repo);
        settings.set("app-public", &json!(false)).await?;
        let server = Server::start_with(&fixture, github_only_env(), None, None, {
            let clock = clock.clone();
            move |app| app.with_clock(move || clock.load(Ordering::Relaxed))
        })
        .await?;
        let config = github_cli_config(&fixture, github_only_env())?;
        let command = ["oxshelf:sign-in-code", "--id=1"];
        let output = github_cli(&fixture, &config, &command).await?;
        assert!(output.contains("valid for 15 minutes"));
        assert!(output.contains("https://wiki.example.test/login/code"));
        assert!(output.contains("MFA still applies."));
        let code = extract_code(&output)?;
        let sibling = github_cli(
            &fixture,
            &config,
            &["oxshelf:sign-in-code", &format!("--email={ADMIN_EMAIL}")],
        )
        .await?;
        assert_ne!(code, extract_code(&sibling)?);
        let mut a = server.client();
        let mut b = server.client();
        let first = a.get("/login/code").await?;
        let second = b.get("/login/code").await?;
        assert_eq!(
            crate::inertia_test::parse_page(&first.text).ok_or("no page")?["component"],
            "Auth/SignInCode"
        );
        a.post_form("/login/code", &[("code", code)]).await?.status(419);
        let post_a = [("_token", first.token()?), ("code", code)];
        let post_b = [("_token", second.token()?), ("code", code)];
        let (one, two) = tokio::join!(
            a.post_form("/login/code", &post_a),
            b.post_form("/login/code", &post_b)
        );
        let one = one?;
        let two = two?;
        assert_no_credential(&one, code);
        assert_no_credential(&two, code);
        let (winner, loser) = match (one.location()?, two.location()?) {
            ("/", "/login/code") => (&mut a, &mut b),
            ("/login/code", "/") => (&mut b, &mut a),
            redirects => panic!("expected exactly one successful redemption, got {redirects:?}"),
        };
        let page = loser.get("/login/code").await?;
        assert!(page.text.contains("That code is not valid."));
        assert_no_credential(&page, code);
        let csrf = page.token()?.to_owned();
        for rejected in [code, extract_code(&sibling)?] {
            let retry = loser
                .post_form("/login/code", &[("_token", &csrf), ("code", rejected)])
                .await?;
            assert_eq!(retry.location()?, "/login/code");
            assert_no_credential(&retry, rejected);
        }
        let acts = fixture.table("activities");
        let detail: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {acts} WHERE type='auth_login'"
        )))
        .fetch_all(&fixture.pool)
        .await?;
        assert_eq!(detail.len(), 1);
        assert!(detail[0].starts_with("sign_in_code; (1)"));
        assert_no_session_credential(&server, code)?;
        clock.fetch_add(299, Ordering::Relaxed);
        winner.get("/my-account/auth").await?.status(200);
        clock.fetch_add(1, Ordering::Relaxed);
        assert_eq!(winner.get("/my-account/auth").await?.location()?, "/login");
        assert!(
            winner
                .get("/login")
                .await?
                .text
                .contains("Your session has ended.")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_code_refuses_expiry_tampering_and_mfa_reset_and_has_a_separate_throttle() -> Result<()> {
    live(|fixture| async move {
        let clock = Arc::new(AtomicU64::new(u64::try_from(now_unix())?));
        let standard = Server::start(&fixture, vec![], None, None).await?;
        let mut outside = standard.client();
        outside.get("/login/code").await?.status(404);
        outside.post_form("/login/code", &[]).await?.status(404);
        let cmd = ["oxshelf:sign-in-code", "--id=1"];
        let err = github_cli(&fixture, &github_cli_config(&fixture, vec![])?, &cmd)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("APP_KEY"));
        let err = github_cli(
            &fixture,
            &github_cli_config(&fixture, vec![("APP_KEY", FIXTURE_KEY.into())])?,
            &cmd,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("GITHUB_LOGIN_ONLY"));

        let server = Server::start_with(&fixture, github_only_env(), None, None, {
            let clock = clock.clone();
            move |app| app.with_clock(move || clock.load(Ordering::Relaxed))
        })
        .await?;
        let config = github_cli_config(&fixture, github_only_env())?;
        let output = github_cli(&fixture, &config, &cmd).await?;
        let code = extract_code(&output)?;
        let key = config.app_key().ok_or("missing fixture key")?.as_bytes();
        let valid = oxshelf_core::access::sign_in_code::verify(key, code, clock.load(Ordering::Relaxed))?;
        let mut client = server.client();
        let csrf = client.get("/login/code").await?.token()?.to_owned();
        let tampered = format!("{}{}", &code[..91], if code.ends_with('a') { 'b' } else { 'a' });
        let response = client
            .post_form("/login/code", &[("_token", &csrf), ("code", &tampered)])
            .await?;
        assert_eq!(response.location()?, "/login/code");
        assert_no_credential(&response, &tampered);

        clock.store(valid.expires_at(), Ordering::Relaxed);
        let response = client
            .post_form("/login/code", &[("_token", &csrf), ("code", code)])
            .await?;
        assert_eq!(response.location()?, "/login/code");
        clock.store(valid.expires_at() - 1, Ordering::Relaxed);
        github_cli(&fixture, &config, &["bookstack:reset-mfa", "--id=1", "-f"]).await?;
        let response = client
            .post_form("/login/code", &[("_token", &csrf), ("code", code)])
            .await?;
        assert_eq!(response.location()?, "/login/code");

        for _ in 3..30 {
            client
                .post_form("/login/code", &[("_token", &csrf), ("code", "invalid")])
                .await?
                .status(302);
        }
        client
            .post_form("/login/code", &[("_token", &csrf), ("code", "invalid")])
            .await?
            .status(429);
        client
            .post_form("/logout", &[("_token", &csrf)])
            .await?
            .status(302);
        assert_no_session_credential(&server, code)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_code_is_revoked_by_every_password_write() -> Result<()> {
    live(|fixture| async move {
        let server = Server::start(&fixture, github_only_env(), None, None).await?;
        let config = github_cli_config(&fixture, github_only_env())?;
        let repo = &fixture.repo;
        let epoch = || async {
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                repo.external_session_candidate(1, None)
                    .await?
                    .ok_or("missing fixture admin")?
                    .security_epoch(),
            )
        };
        let email = repo.user_context(1).await?.user().email.clone();
        for write in ["admin replacement", "own change", "reset"] {
            let output = github_cli(&fixture, &config, &["oxshelf:sign-in-code", "--id=1"]).await?;
            let code = extract_code(&output)?.to_owned();
            let before = epoch().await?;
            let admin = repo.user_context(1).await?;
            match write {
                "admin replacement" => {
                    let patch = oxshelf_core::api_admin::UserPatch {
                        password: Some("replacement-password-1"),
                        ..Default::default()
                    };
                    repo.patch_user(&admin, 1, &patch).await?;
                }
                "own change" => {
                    repo.change_password(&admin, "replacement-password-1", "replacement-password-2")
                        .await?;
                }
                _ => {
                    let (stored, token) = repo
                        .create_password_reset(&email)
                        .await?
                        .ok_or("no reset issued")?;
                    assert!(
                        repo.consume_password_reset(&stored, &token, "replacement-password-3")
                            .await?
                    );
                }
            }
            assert_eq!(
                epoch().await?,
                before + 1,
                "{write} must advance the security epoch"
            );
            let mut client = server.client();
            let csrf = client.get("/login/code").await?.token()?.to_owned();
            let response = client
                .post_form("/login/code", &[("_token", &csrf), ("code", &code)])
                .await?;
            assert_eq!(
                response.location()?,
                "/login/code",
                "{write} must revoke the code"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn invites_and_admin_self_edits_advance_the_epoch_and_keep_the_editing_session() -> Result<()> {
    live(|fixture| async move {
        let repo = &fixture.repo;
        let epoch = |id: u32| async move {
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                repo.external_session_candidate(id, None)
                    .await?
                    .ok_or("missing account")?
                    .security_epoch(),
            )
        };
        let admin = repo.user_context(1).await?;
        let invited = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "invited-placeholder@example.test",
                    password: None,
                    role_ids: &[],
                },
            )
            .await?;
        let invite = repo.create_invite(&admin, invited.id).await?;
        let before = epoch(invited.id).await?;
        assert!(repo.consume_invite(&invite, "invited-placeholder-pass").await?);
        assert_eq!(
            epoch(invited.id).await?,
            before + 1,
            "an accepted invitation writes a password"
        );

        let server = Server::start(&fixture, vec![], None, None).await?;
        let mut client = server.client();
        client.login_standard(ADMIN_EMAIL, ADMIN_PASS).await?.status(302);
        let csrf = client.get("/settings/users/1").await?.token()?.to_owned();
        let role_user = fixture.table("role_user");
        let roles: Vec<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT role_id FROM {role_user} WHERE user_id=1"
        )))
        .fetch_all(&fixture.pool)
        .await?;
        let name = admin.user().name.clone();
        let email = admin.user().email.clone();
        let roles: Vec<String> = roles.iter().map(u32::to_string).collect();
        let mut form = vec![
            ("_token", csrf.as_str()),
            ("_method", "PUT"),
            ("name", name.as_str()),
            ("email", email.as_str()),
            ("password", "admin-self-edit-pass"),
            ("password-confirm", "admin-self-edit-pass"),
        ];
        form.extend(roles.iter().map(|role| ("roles[]", role.as_str())));
        let before = epoch(1).await?;
        let saved = client.post_form("/settings/users/1", &form).await?;
        assert_eq!(saved.location()?, "/settings/users");
        assert_eq!(epoch(1).await?, before + 1);
        client.get("/my-account/auth").await?.status(200);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_refuses_default_bookstack_credentials_until_operator_replacement() -> Result<()> {
    live(|fixture| async move {
        let users = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email=?,password=? WHERE id=1"
        )))
        .bind("admin@admin.com")
        .bind(bcrypt::hash("password", 4)?)
        .execute(&fixture.pool)
        .await?;
        let config = github_cli_config(&fixture, github_only_env())?;
        let error = oxshelf::validate_server_auth(&config, &fixture.repo)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("admin@admin.com"));
        assert!(error.contains("bookstack:create-admin --initial"));
        github_cli(
            &fixture,
            &config,
            &[
                "bookstack:create-admin",
                "--initial",
                "--email=jane@example.test",
                "--name=Jane Van Placeholder",
                "--password=a-fictional-password",
                "-n",
            ],
        )
        .await?;
        oxshelf::validate_server_auth(&config, &fixture.repo).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_admin_cannot_invite_resend_or_detach_github() -> Result<()> {
    live(|fixture| async move {
        let mock = checked_mock();
        let server = Server::start(&fixture, github_only_env(), None, Some(mock)).await?;
        link_fixture_admin(&fixture).await?;
        let mut admin = server.client();
        let (reply, _) = github_callback(&mut admin, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/");
        let csrf = admin.get("/my-account/auth").await?.token()?.to_owned();
        let result = admin
            .post_form("/login/service/github/detach", &[("_token", &csrf)])
            .await?;
        assert_eq!(result.location()?, "/my-account/auth#social-accounts");
        assert!(
            admin
                .get("/my-account/auth")
                .await?
                .text
                .contains("the only way to sign in here")
        );
        assert!(github_account_exists(&fixture).await?);
        let create = admin
            .post_form(
                "/settings/users/create",
                &[
                    ("_token", &csrf),
                    ("send_invite", "true"),
                    ("name", "Jane Van Placeholder"),
                    ("email", "invitee@example.test"),
                ],
            )
            .await?;
        assert_eq!(create.location()?, "/settings/users/create");
        assert!(
            admin
                .get("/settings/users/create")
                .await?
                .text
                .contains("Invitations are off")
        );
        let resend = admin
            .post_form("/settings/users/1/resend-invite", &[("_token", &csrf)])
            .await?;
        assert_eq!(resend.location()?, "/settings/users/1");
        assert!(
            admin
                .get("/settings/users/1")
                .await?
                .text
                .contains("Invitations are off")
        );

        let actor = fixture.repo.user_context(1).await?;
        let token = oxshelf_core::api_tokens::ApiTokenRepo::new(&fixture.repo)
            .create(&actor, 1, "Fixture client", None)
            .await?;
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/users")
            .header(
                header::AUTHORIZATION,
                format!("Token {}:{}", token.token.token_id, token.secret),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"name":"Jane Van Placeholder","email":"invitee@example.test","send_invite":true})
                    .to_string(),
            ))?;
        let response = server.router.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = to_bytes(response.into_body(), 1024 * 1024).await?;
        assert!(String::from_utf8_lossy(&body).contains("Invitations are off"));
        assert!(server.mail.take()?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_evidence_survives_mfa_and_password_rotation_and_expires_for_web_api_and_metadata()
-> Result<()> {
    live(|fixture| async move {
        let initial = 1_800_000_000;
        let clock = Arc::new(AtomicU64::new(initial));
        let mock = checked_mock();
        let mut env = github_only_env();
        env.push(("APP_THEME", "github-session-probe".into()));
        let server = Server::start_with(&fixture, env, None, Some(mock), {
            let clock = clock.clone();
            move |app| app.with_clock(move || clock.load(Ordering::Relaxed))
        })
        .await?;
        let settings = SettingsRepo::new(&fixture.repo);
        settings.set("app-public", &json!(false)).await?;
        link_fixture_admin(&fixture).await?;
        let key = oxshelf_core::config::AppKey::parse(FIXTURE_KEY)?;
        let mfa = MfaValueRepo::new(&fixture.repo);
        mfa.upsert_backup_codes(Some(&key), 1, &["abc12-def34".into(), "abc12-def35".into()])
            .await?;
        let mut pending = server.client();
        let (reply, _) = github_callback(&mut pending, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/mfa/verify");
        let csrf = pending.get("/mfa/verify").await?.token()?.to_owned();
        clock.store(initial + 300, Ordering::Relaxed);
        let refused = pending
            .post_form(
                "/mfa/backup_codes/verify",
                &[("_token", &csrf), ("code", "abc12-def34")],
            )
            .await?;
        assert_eq!(refused.location()?, "/login");
        assert_eq!(pending.get("/my-account/auth").await?.location()?, "/login");

        let mut client = server.client();
        let (reply, _) = github_callback(&mut client, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/mfa/verify");
        let csrf = client.get("/mfa/verify").await?.token()?.to_owned();
        let verified = client
            .post_form(
                "/mfa/backup_codes/verify",
                &[("_token", &csrf), ("code", "abc12-def34")],
            )
            .await?;
        assert_eq!(verified.location()?, "/");
        let csrf = client.get("/my-account/auth").await?.token()?.to_owned();
        let change = client
            .post_form(
                "/my-account/auth/password",
                &[
                    ("_token", &csrf),
                    ("_method", "PUT"),
                    ("password-current", ADMIN_PASS),
                    ("password", "new-fixture-passphrase"),
                    ("password-confirm", "new-fixture-passphrase"),
                ],
            )
            .await?;
        assert_eq!(change.location()?, "/my-account/auth");
        clock.store(initial + 599, Ordering::Relaxed);
        client.get("/my-account/auth").await?.status(200);
        client.get("/api/books").await?.status(200);
        assert!(client.get("/licenses").await?.text.contains("metadata member"));
        clock.store(initial + 600, Ordering::Relaxed);
        client.get("/api/books").await?.status(403);
        assert!(client.get("/licenses").await?.text.contains("metadata guest"));
        assert_eq!(client.get("/my-account/auth").await?.location()?, "/login");

        let config = github_cli_config(&fixture, github_only_env())?;
        clock.store(u64::try_from(now_unix())?, Ordering::Relaxed);
        let output = github_cli(&fixture, &config, &["oxshelf:sign-in-code", "--id=1"]).await?;
        let code = extract_code(&output)?;
        let mut recovery = server.client();
        let csrf = recovery.get("/login/code").await?.token()?.to_owned();
        let response = recovery
            .post_form("/login/code", &[("_token", &csrf), ("code", code)])
            .await?;
        assert_eq!(response.location()?, "/mfa/verify");
        assert_no_credential(&response, code);
        assert_no_session_credential(&server, code)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_ends_pre_existing_password_sessions_only_when_the_org_list_is_set() -> Result<()> {
    live(|fixture| async move {
        let list = Server::start(&fixture, github_gate_env(), None, None).await?;
        let mut client = list.client();
        client.login_standard(ADMIN_EMAIL, ADMIN_PASS).await?.status(302);
        client.get("/my-account/auth").await?.status(200);
        let id = client.session_id()?;
        let bytes = session_store(&list).read(id)?.ok_or("no password session")?;
        for with_list in [false, true] {
            let mut env = github_only_env();
            if !with_list {
                env.retain(|(key, _)| *key != "GITHUB_ALLOWED_ORGS");
            }
            let server = Server::start(&fixture, env, None, None).await?;
            session_store(&server).write(id, &bytes)?;
            let mut moved = server.client();
            moved.cookie = client.cookie.clone();
            let page = moved.get("/my-account/auth").await?;
            if with_list {
                assert_eq!(page.location()?, "/login");
            } else {
                page.status(200);
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_ends_a_pending_password_login_from_before_the_mode() -> Result<()> {
    live(|fixture| async move {
        let key = oxshelf_core::config::AppKey::parse(FIXTURE_KEY)?;
        MfaValueRepo::new(&fixture.repo)
            .upsert_backup_codes(Some(&key), 1, &["abc12-def34".into()])
            .await?;
        let mut before_env = github_gate_env();
        before_env.push(("APP_KEY", FIXTURE_KEY.into()));
        let before = Server::start(&fixture, before_env, None, None).await?;
        let mut client = before.client();
        let reply = client.login_standard(ADMIN_EMAIL, ADMIN_PASS).await?;
        assert_eq!(reply.location()?, "/mfa/verify");
        let id = client.session_id()?;
        let bytes = session_store(&before).read(id)?.ok_or("no pending session")?;

        let mut env = github_only_env();
        env.retain(|(key, _)| *key != "GITHUB_ALLOWED_ORGS");
        let server = Server::start(&fixture, env, None, None).await?;
        session_store(&server).write(id, &bytes)?;
        let mut moved = server.client();
        moved.cookie = client.cookie.clone();
        assert_eq!(moved.get("/mfa/verify").await?.location()?, "/login");
        let csrf = moved
            .get("/login?prevent_auto_init=true")
            .await?
            .token()?
            .to_owned();
        let response = moved
            .post_form(
                "/mfa/backup_codes/verify",
                &[("_token", &csrf), ("code", "abc12-def34")],
            )
            .await?;
        assert_ne!(response.location().ok(), Some("/"));
        assert_eq!(moved.get("/my-account/auth").await?.location()?, "/login");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn github_only_seeded_admin_can_redeem_a_code_and_link_github_without_a_password() -> Result<()> {
    live(|fixture| async move {
        let mock = checked_mock();
        let server = Server::start(&fixture, github_only_env(), None, Some(mock)).await?;
        // Match a fresh OxShelf seed; the shared social harness sets a test password by default.
        let users = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET password='!' WHERE id=1"
        )))
        .execute(&fixture.pool)
        .await?;
        let config = github_cli_config(&fixture, github_only_env())?;
        let output = github_cli(&fixture, &config, &["oxshelf:sign-in-code", "--id=1"]).await?;
        let code = extract_code(&output)?;
        let mut client = server.client();
        let csrf = client.get("/login/code").await?.token()?.to_owned();
        assert_eq!(
            client
                .post_form("/login/code", &[("_token", &csrf), ("code", code)])
                .await?
                .location()?,
            "/"
        );
        let account = client.get("/my-account/auth").await?;
        account.status(200);
        let (linked, _) = github_callback(&mut client, "/login/service/github").await?;
        assert_eq!(linked.location()?, "/my-account/auth#social_accounts");
        assert!(github_account_exists(&fixture).await?);
        let mut new_browser = server.client();
        let (reply, _) = github_callback(&mut new_browser, "/login/service/github").await?;
        assert_eq!(reply.location()?, "/");
        new_browser.get("/my-account/auth").await?.status(200);
        Ok(())
    })
    .await
}
