//! M6 migration, transaction and attribution invariants against a live database.

#[path = "common/fixture.rs"]
mod fixture;
#[path = "common/mysql.rs"]
mod mysql;

use fixture::{Fixture, Result};
use oxshelf_core::{
    DomainError,
    config::OxShelfConfig,
    entities::ContainerInput,
    mcp::{
        McpAttribution, McpClientVerdict, McpOAuthStore,
        store::{
            Approval, Authorization, ClientMetadata, CodeExchange, CodeProof, Digest, Grant, PendingAction,
            RefreshExchange, TokenPair,
        },
        with_mcp_attribution,
    },
    revisions::PageInput,
    schema::{Baseline, TablePrefix, migrate, migrate_oxshelf},
    users::UserInput,
};
use sqlx::AssertSqlSafe;
use time::{Duration, OffsetDateTime};

const CALLBACK: &str = "https://agent.example.test/callback";
const OTHER: &str = "https://agent.example.test/second";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const NOW: OffsetDateTime = match OffsetDateTime::from_unix_timestamp(1796731200) {
    Ok(now) => now,
    Err(_) => panic!("fixed fixture timestamp out of range"),
};

async fn live<T, Fut>(test: T) -> Result
where
    T: FnOnce(std::sync::Arc<Fixture>, TablePrefix) -> Fut,
    Fut: std::future::Future<Output = Result> + Send + 'static,
{
    let Some(url) = mysql::test_url()? else {
        return Ok(());
    };
    let prefix = mysql::unique_prefix()?;
    let f = std::sync::Arc::new(Fixture::connect(&url, prefix.clone()).await?);
    f.install().await?;
    let result = tokio::spawn(test(f.clone(), prefix)).await;
    f.cleanup().await?;
    result?
}

fn metadata(id: &str, callbacks: &[&str]) -> ClientMetadata {
    ClientMetadata {
        client_id: id.to_owned(),
        name: Some("Example agent".to_owned()),
        client_uri: None,
        logo_uri: None,
        redirect_uris: callbacks.iter().map(|uri| (*uri).to_owned()).collect(),
        family: "other".to_owned(),
    }
}

fn auth(scopes: &[&str]) -> Authorization {
    Authorization {
        redirect_uri: CALLBACK.to_owned(),
        code_challenge: CHALLENGE.to_owned(),
        resource: Some("https://wiki.example.test/mcp".to_owned()),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
    }
}

fn proof(client_id: &str) -> CodeProof<'_> {
    CodeProof {
        client_id,
        redirect_uri: CALLBACK,
        verifier: VERIFIER,
    }
}

fn pair(label: &str, now: OffsetDateTime) -> TokenPair {
    TokenPair {
        scopes: None,
        access_hash: Digest::of(&format!("access-{label}")),
        access_expires_at: now + Duration::hours(1),
        refresh: Some((Digest::of(&format!("refresh-{label}")), now + Duration::days(180))),
    }
}

fn approval(user_id: u32, label: &str) -> Approval {
    Approval {
        user_id,
        security_epoch: 0,
        mfa_verified: false,
        identity: oxshelf_core::mcp::store::GrantIdentity {
            client_name: "MCP test client".into(),
            client_host: "localhost".into(),
            client_verdict: McpClientVerdict::LocalProgram,
        },
        family: "other".to_owned(),
        code_hash: Digest::of(label),
        expires_at: NOW + Duration::minutes(5),
    }
}

async fn approve(
    store: McpOAuthStore<'_>,
    client: &str,
    user: u32,
    scopes: &[&str],
    code: &str,
) -> Result<Grant> {
    let pending = store
        .insert_pending(
            client,
            &auth(scopes),
            Some("browser-state"),
            NOW + Duration::minutes(30),
            NOW,
        )
        .await?;
    assert_eq!(
        store
            .find_live_pending(&pending, NOW)
            .await?
            .ok_or("missing request")?
            .state
            .as_deref(),
        Some("browser-state")
    );
    let (grant, _) = store
        .decide_pending(&pending, NOW, |_, _, _| {
            Ok(PendingAction::<()>::Approve {
                approval: approval(user, code),
                redisplay: None,
            })
        })
        .await?
        .and_then(|decision| decision.approved)
        .ok_or("approval failed")?;
    assert!(store.find_live_pending(&pending, NOW).await?.is_none());
    Ok(grant)
}

async fn count(f: &Fixture, name: &'static str) -> Result<i64> {
    let table = f.table(name);
    Ok(
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&f.pool)
            .await?,
    )
}

#[tokio::test]
async fn additive_upgrade_seeds_once_and_leaves_bookstack_ledger_intact() -> Result {
    live(|f, prefix| async move {
        assert!(f.repo.revision_attribution(1).await?.is_none());
        assert!(f.repo.activity_attributions(&[1]).await?.is_empty());
        let perms = f.table("role_permissions");
        let pivot = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {pivot} (permission_id, role_id) SELECT id, 3 FROM {perms} WHERE name='access-api'"
        ))).execute(&f.pool).await?;
        let (first, second) = tokio::join!(migrate_oxshelf(&f.pool, &prefix), migrate_oxshelf(&f.pool, &prefix));
        first?;
        second?;
        let roles = |permission| {
            sqlx::query_scalar::<_, u32>(AssertSqlSafe(format!(
                "SELECT rp.role_id FROM {pivot} rp JOIN {perms} p ON p.id=rp.permission_id WHERE p.name=? ORDER BY rp.role_id"
            )))
            .bind(permission)
        };
        let seeded = roles("access-mcp").fetch_all(&f.pool).await?;
        assert!(seeded.contains(&1) && seeded.contains(&3));
        assert_eq!(seeded, roles("access-api").fetch_all(&f.pool).await?);
        sqlx::query(AssertSqlSafe(format!(
            "DELETE rp FROM {pivot} rp JOIN {perms} p ON p.id=rp.permission_id WHERE p.name='access-mcp' AND role_id=3"
        ))).execute(&f.pool).await?;
        migrate_oxshelf(&f.pool, &prefix).await?;
        assert!(!roles("access-mcp").fetch_all(&f.pool).await?.contains(&3));
        assert_eq!(migrate(&f.pool, &prefix).await?, Baseline::Existing);
        assert_eq!(count(&f, "migrations").await?, 103);
        assert_eq!(count(&f, "oxshelf_migrations").await?, oxshelf_core::schema::additive_migrations().0.len() as i64);
        Ok(())
    }).await
}

#[tokio::test]
async fn cimd_conflicts_and_callback_removal_fail_closed() -> Result {
    live(|f, prefix| async move {
        migrate_oxshelf(&f.pool, &prefix).await?;
        let store = f.repo.mcp_oauth();
        let id = "https://agent.example.test/client";
        let initial = metadata(id, &[CALLBACK, OTHER]);
        let original = store
            .upsert_or_refresh_cimd_client(None, &initial, NOW)
            .await?
            .ok_or("missing client")?;
        let left = metadata(id, &[CALLBACK]);
        let right = metadata(id, &[OTHER]);
        let (a, b) = tokio::join!(
            store.upsert_or_refresh_cimd_client(Some(&original), &left, NOW),
            store.upsert_or_refresh_cimd_client(Some(&original), &right, NOW)
        );
        assert!(a?.is_some() && b?.is_some());
        let current = store
            .client_by_id(&original.id)
            .await?
            .ok_or("missing CIMD client")?;
        assert!(current.redirect_uris.is_empty());
        assert!(current.metadata_fetched_at > original.metadata_fetched_at);

        let refreshed = store
            .upsert_or_refresh_cimd_client(Some(&current), &initial, NOW)
            .await?
            .ok_or("no refresh")?;
        let scopes = ["mcp:read", "offline_access"];
        approve(store, &original.id, 1, &scopes, "removed-callback-code").await?;
        let pending = store
            .insert_pending(
                &original.id,
                &auth(&scopes),
                None,
                NOW + Duration::minutes(30),
                NOW,
            )
            .await?;
        store.invalidate_cimd_client(id, NOW).await?;
        let attempted = store
            .upsert_or_refresh_cimd_client(Some(&refreshed), &initial, NOW)
            .await?
            .ok_or("lost tombstone")?;
        assert!(attempted.redirect_uris.is_empty());
        assert!(
            store
                .decide_pending(&pending, NOW, |_, _, _| Err::<PendingAction<()>, _>(
                    sqlx::Error::Protocol("invalid callback reached decision".into())
                ))
                .await?
                .is_none()
        );
        assert!(store.find_live_pending(&pending, NOW).await?.is_none());
        assert_eq!(
            store
                .exchange_code(&Digest::of("removed-callback-code"), proof(id), NOW, |_, _, _| {
                    Some(pair("bad", NOW))
                })
                .await?,
            CodeExchange::Rejected
        );
        assert_eq!(count(&f, "mcp_tokens").await?, 0);

        let spaced = format!("{id} ");
        assert!(store.find_client(&spaced).await?.is_none());
        let dcr = store
            .insert_dcr_client(&metadata(&spaced, &[CALLBACK]), NOW)
            .await?;
        assert_eq!(
            store
                .find_client(&spaced)
                .await?
                .ok_or("missing byte-exact client")?
                .id,
            dcr
        );
        assert_eq!(
            store.find_client(id).await?.ok_or("missing original client")?.id,
            original.id
        );
        store.invalidate_cimd_client(&spaced, NOW).await?;
        assert!(
            store
                .upsert_or_refresh_cimd_client(None, &metadata(&spaced, &[OTHER]), NOW)
                .await?
                .is_none()
        );
        assert_eq!(
            store
                .client_by_id(&dcr)
                .await?
                .ok_or("lost DCR client")?
                .redirect_uris,
            [CALLBACK]
        );

        let unseen = metadata("https://agent.example.test/not-yet-registered", &[CALLBACK]);
        store.invalidate_cimd_client(&unseen.client_id, NOW).await?;
        assert!(
            store
                .upsert_or_refresh_cimd_client(None, &unseen, NOW)
                .await?
                .ok_or("lost initial tombstone")?
                .redirect_uris
                .is_empty()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn code_race_pkce_grant_reuse_and_replay() -> Result {
    live(|f, prefix| async move {
        migrate_oxshelf(&f.pool, &prefix).await?;
        let store = f.repo.mcp_oauth();
        let client = store
            .insert_dcr_client(&metadata("dcr-client", &[CALLBACK]), NOW)
            .await?;
        let offline = ["mcp:read", "offline_access"];
        let grant = approve(store, &client, 1, &offline, "first-code").await?;
        let reused = approve(store, &client, 1, &["offline_access", "mcp:read"], "race-code").await?;
        let read = approve(store, &client, 1, &["mcp:read"], "read-code").await?;
        assert_eq!(grant.id, reused.id);
        assert_ne!(grant.id, read.id);

        let bad = CodeProof {
            verifier: "not-an-s256-verifier",
            ..proof("dcr-client")
        };
        assert_eq!(
            store
                .exchange_code(&Digest::of("first-code"), bad, NOW, |_, _, _| Some(pair(
                    "invalid", NOW
                )))
                .await?,
            CodeExchange::Rejected
        );
        assert_eq!(
            store
                .exchange_code(&Digest::of("first-code"), proof("dcr-client"), NOW, |_, _, _| {
                    None
                })
                .await?,
            CodeExchange::Replayed
        );

        let hash = Digest::of("race-code");
        let (a, b) = tokio::join!(
            store.exchange_code(&hash, proof("dcr-client"), NOW, |_, _, _| Some(pair("a", NOW))),
            store.exchange_code(&hash, proof("dcr-client"), NOW, |_, _, _| Some(pair("b", NOW))),
        );
        assert!(matches!(
            (a?, b?),
            (CodeExchange::Issued(_), CodeExchange::Replayed)
                | (CodeExchange::Replayed, CodeExchange::Issued(_))
        ));
        assert_eq!(count(&f, "mcp_tokens").await?, 1);
        assert!(store.authenticate_access_token("access-a", NOW).await?.is_none());
        assert!(store.authenticate_access_token("access-b", NOW).await?.is_none());
        assert_eq!(
            store
                .connections(1)
                .await?
                .iter()
                .filter(|c| c.grant.revoked_at.is_none())
                .count(),
            2
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_retry_only_replaces_an_unused_successor_and_replay_revokes_grant() -> Result {
    live(|f, prefix| async move {
        migrate_oxshelf(&f.pool, &prefix).await?;
        let store = f.repo.mcp_oauth();
        let client = store
            .insert_dcr_client(&metadata("refresh-client", &[CALLBACK]), NOW)
            .await?;
        let grant = approve(store, &client, 1, &["mcp:read", "offline_access"], "refresh-code").await?;
        assert!(matches!(
            store
                .exchange_code(
                    &Digest::of("refresh-code"),
                    proof("refresh-client"),
                    NOW,
                    |_, _, _| Some(pair("original", NOW))
                )
                .await?,
            CodeExchange::Issued(_)
        ));
        assert_eq!(
            store
                .authenticate_access_token("access-original", NOW)
                .await?
                .ok_or("initial token unavailable")?
                .grant
                .id,
            grant.id
        );
        let original = Digest::of("refresh-original");
        let t1 = NOW + Duration::seconds(1);
        let t2 = NOW + Duration::seconds(2);
        assert!(matches!(
            store
                .rotate_refresh(&original, &client, t1, 120, |_, _| Some(pair("successor", t1)))
                .await?,
            RefreshExchange::Issued(_)
        ));
        assert!(
            store
                .authenticate_access_token("access-original", t1)
                .await?
                .is_none()
        );
        assert!(matches!(
            store
                .rotate_refresh(&original, &client, t2, 120, |_, _| Some(pair("retry", t2)))
                .await?,
            RefreshExchange::Issued(_)
        ));
        assert!(
            store
                .authenticate_access_token("access-successor", t2)
                .await?
                .is_none()
        );
        // Usage at the precise issuance time still marks this successor used, with its grant inside the throttle window.
        assert!(
            store
                .authenticate_access_token("access-retry", t2)
                .await?
                .is_some()
        );
        assert_eq!(store.connections(1).await?[0].grant.last_used_at, Some(NOW));
        assert_eq!(
            store
                .rotate_refresh(&original, &client, t2, 120, |_, _| Some(pair("replay", t2)))
                .await?,
            RefreshExchange::Replayed
        );
        assert!(
            store
                .authenticate_access_token("access-retry", t2)
                .await?
                .is_none()
        );
        assert_eq!(store.connections(1).await?[0].grant.revoked_at, Some(t2));

        approve(store, &client, 1, &["mcp:read", "offline_access"], "late-code").await?;
        store
            .exchange_code(
                &Digest::of("late-code"),
                proof("refresh-client"),
                NOW,
                |_, _, _| Some(pair("late-original", NOW)),
            )
            .await?;
        let late = Digest::of("refresh-late-original");
        store
            .rotate_refresh(&late, &client, NOW, 120, |_, _| Some(pair("late-successor", NOW)))
            .await?;
        assert_eq!(
            store
                .rotate_refresh(&late, &client, NOW + Duration::seconds(121), 120, |_, _| Some(
                    pair("late-reuse", NOW)
                ))
                .await?,
            RefreshExchange::Replayed
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revocation_user_cascade_and_pruning() -> Result {
    live(|f, prefix| async move {
        migrate_oxshelf(&f.pool, &prefix).await?;
        let store = f.repo.mcp_oauth();
        let admin = f.repo.user_context(1).await?;
        let repo = f.repo.clone().with_auth_options(&OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("BCRYPT_ROUNDS", "4"),
        ])?);
        let role = repo
            .create_role(
                &admin,
                &oxshelf_core::roles::RoleInput {
                    name: "OAuth test role",
                    description: "",
                    external_auth_id: "",
                    mfa_enforced: false,
                    permissions: &[oxshelf_core::permissions::Permission::AccessMcp],
                },
            )
            .await?;
        let other_user = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "OAuth test user",
                    email: "oauth@example.test",
                    password: Some("fixture password"),
                    role_ids: &[role.id],
                },
            )
            .await?
            .id;
        let client = store
            .insert_dcr_client(&metadata("revocation-client", &[CALLBACK]), NOW)
            .await?;
        let other_client = store
            .insert_dcr_client(&metadata("other-client", &[CALLBACK]), NOW)
            .await?;
        let scopes = ["mcp:read", "offline_access"];
        let grant = approve(store, &client, other_user, &scopes, "revoke-code").await?;
        store
            .exchange_code(
                &Digest::of("revoke-code"),
                proof("revocation-client"),
                NOW,
                |_, _, _| Some(pair("revoke", NOW)),
            )
            .await?;
        let access = Digest::of("access-revoke");
        store.revoke_live_token_grant(&access, &other_client, NOW).await?;
        store
            .revoke_live_token_grant(&access, &client, NOW + Duration::hours(2))
            .await?;
        assert!(!store.revoke_grant(&grant.id, 1, NOW).await?);
        assert!(
            store
                .authenticate_access_token("access-revoke", NOW)
                .await?
                .is_some()
        );
        let refresh = Digest::of("refresh-revoke");
        store
            .revoke_live_token_grant(&refresh, &client, NOW + Duration::hours(2))
            .await?;
        assert!(
            store
                .authenticate_access_token("access-revoke", NOW + Duration::seconds(1))
                .await?
                .is_none()
        );

        approve(store, &client, other_user, &scopes, "account-code").await?;
        store
            .exchange_code(
                &Digest::of("account-code"),
                proof("revocation-client"),
                NOW,
                |_, _, _| Some(pair("account", NOW)),
            )
            .await?;
        assert_eq!(store.revoke_all_for_user(other_user, NOW).await?, 1);
        assert_eq!(store.revoke_all_for_user(other_user, NOW).await?, 0);
        assert!(
            store
                .authenticate_access_token("access-account", NOW)
                .await?
                .is_none()
        );
        approve(store, &client, other_user, &scopes, "delete-code").await?;
        store
            .exchange_code(
                &Digest::of("delete-code"),
                proof("revocation-client"),
                NOW,
                |_, _, _| Some(pair("delete", NOW)),
            )
            .await?;
        repo.delete_user(&admin, other_user, None).await?;
        for table in ["mcp_grants", "mcp_authorization_codes", "mcp_tokens"] {
            assert_eq!(count(&f, table).await?, 0);
        }

        let old = NOW - Duration::days(120);
        let stale_cimd = "https://unused.example.test/client";
        store.invalidate_cimd_client(stale_cimd, old).await?;
        let stale = store
            .insert_dcr_client(&metadata("unused-client", &[CALLBACK]), old)
            .await?;
        let pending = store
            .insert_pending(&stale, &auth(&scopes), None, old + Duration::minutes(30), old)
            .await?;
        let retained = approve(store, &client, 1, &scopes, "prune-code").await?;
        store
            .exchange_code(
                &Digest::of("prune-code"),
                proof("revocation-client"),
                NOW,
                |_, _, _| Some(pair("retained", NOW)),
            )
            .await?;
        let revoked = approve(store, &client, 1, &["mcp:read"], "old-code").await?;
        let result = store
            .exchange_code(
                &Digest::of("old-code"),
                proof("revocation-client"),
                NOW,
                |_, _, _| {
                    Some(TokenPair {
                        refresh: None,
                        ..pair("expired", old)
                    })
                },
            )
            .await?;
        let CodeExchange::Issued(token_id) = result else {
            return Err("expired test token was not issued".into());
        };
        store.revoke_grant(&revoked.id, 1, old).await?;
        let tokens = f.table("mcp_tokens");
        let (access_expiry, refresh_expiry): (OffsetDateTime, Option<OffsetDateTime>) =
            sqlx::query_as(AssertSqlSafe(format!(
                "SELECT access_expires_at, refresh_expires_at FROM {tokens} WHERE id=?"
            )))
            .bind(token_id)
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(access_expiry, old + Duration::hours(1));
        assert_eq!(refresh_expiry, None);
        let removed = store
            .prune_expired(NOW + Duration::minutes(6), 90, Duration::days(7))
            .await?;
        assert_eq!(
            (
                removed.pending,
                removed.codes,
                removed.tokens,
                removed.grants,
                removed.clients
            ),
            (1, 1, 1, 1, 2)
        );
        assert!(store.find_live_pending(&pending, NOW).await?.is_none());
        assert!(store.find_client(stale_cimd).await?.is_none());
        assert_eq!(store.connections(1).await?[0].grant.id, retained.id);
        assert_eq!(
            store
                .exchange_code(
                    &Digest::of("prune-code"),
                    proof("revocation-client"),
                    NOW + Duration::minutes(7),
                    |_, _, _| None
                )
                .await?,
            CodeExchange::Replayed
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revision_checks_and_attribution_are_atomic_and_retained() -> Result {
    live(|f, prefix| async move {
        migrate_oxshelf(&f.pool, &prefix).await?;
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &ContainerInput { name: "MCP book", ..Default::default() }).await?;
        let page = repo.create_page(&admin, book.entity.key.id, None, &PageInput {
            name: Some("Original"),
            html: Some("<p>First</p>"),
            ..Default::default()
        }).await?;
        let id = page.entity.key.id;
        let initial = repo.list_revisions(&admin, id).await?.first().ok_or("no first revision")?.id;
        let store = repo.mcp_oauth();
        let client = store.insert_dcr_client(&metadata("revision-client", &[CALLBACK]), NOW).await?;
        let grant = approve(store, &client, 1, &["mcp:read", "mcp:write"], "revision-code").await?;
        let attr = McpAttribution {
            grant_id: Some(grant.id.clone()),
            client_id: "revision-client".to_owned(),
            client_name: "Claimed editor".to_owned(),
            client_host: "agent.example.test".to_owned(),
            client_family: "other".to_owned(),
            client_verdict: McpClientVerdict::Unreviewed,
        };
        let input = PageInput {
            html: Some("<p>Edited</p>"),
            expected_revision_count: Some(page.revision_count),
            ..Default::default()
        };
        let edited = with_mcp_attribution(attr.clone(), repo.update_page(&admin, id, &input)).await?;
        let edited_revision = repo.list_revisions(&admin, id).await?.first().ok_or("no edit revision")?.id;
        assert_eq!(repo.revision_attribution(edited_revision).await?, Some(attr.clone()));
        let table = f.table("activities");
        let activity: u32 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT MAX(id) FROM {table}")))
            .fetch_one(&f.pool).await?;
        assert_eq!(repo.activity_attributions(&[activity]).await?.get(&activity), Some(&attr));
        let activities = count(&f, "activities").await?;
        let revisions = count(&f, "page_revisions").await?;
        assert!(matches!(repo.update_page(&admin, id, &input).await,
            Err(DomainError::RevisionConflict { expected, actual, .. }) if expected == page.revision_count && actual == edited.revision_count));
        assert!(matches!(repo.restore_revision_checked(&admin, id, initial, Some(page.revision_count)).await,
            Err(DomainError::RevisionConflict { expected, actual, .. }) if expected == page.revision_count && actual == edited.revision_count));
        let missing = McpAttribution { grant_id: Some("not-a-grant".to_owned()), ..attr.clone() };
        assert!(with_mcp_attribution(missing, repo.restore_revision_checked(&admin, id, initial, Some(edited.revision_count))).await.is_err());
        assert_eq!(count(&f, "activities").await?, activities);
        assert_eq!(count(&f, "page_revisions").await?, revisions);
        assert_eq!(repo.page(id).await?.ok_or("missing page")?.revision_count, edited.revision_count);

        let restored = repo.restore_revision_checked(&admin, id, initial, Some(edited.revision_count)).await?;
        assert_eq!(restored.revision_count, edited.revision_count + 1);
        assert_eq!(restored.html, page.html);
        assert!(store.revoke_grant(&grant.id, 1, NOW).await?);
        assert_eq!(repo.revision_attribution(edited_revision).await?, Some(attr.clone()));
        store.prune_expired(NOW + Duration::days(91), 90, Duration::days(7)).await?;
        let retained = McpAttribution { grant_id: None, ..attr };
        assert_eq!(repo.revision_attribution(edited_revision).await?, Some(retained.clone()));
        assert_eq!(repo.activity_attributions(&[activity]).await?.get(&activity), Some(&retained));
        repo.delete_revision(&admin, id, edited_revision).await?;
        assert!(repo.revision_attribution(edited_revision).await?.is_none());
        Ok(())
    }).await
}

#[tokio::test]
async fn repository_boot_installs_and_reopens_a_fresh_namespace() -> Result {
    let Some(url) = mysql::test_url()? else {
        return Ok(());
    };
    let prefix = mysql::unique_prefix()?;
    let f = Fixture::connect(&url, prefix.clone()).await?;
    let result: Result = async {
        let url = url::Url::parse(&url)?;
        let port = url.port().unwrap_or(3306).to_string();
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("DB_TABLE_PREFIX", prefix.as_str()),
            ("DB_HOST", url.host_str().ok_or("missing test database hostname")?),
            ("DB_PORT", &port),
            ("DB_DATABASE", url.path().trim_start_matches('/')),
            ("DB_USERNAME", url.username()),
            ("DB_PASSWORD", url.password().unwrap_or_default()),
        ])?;
        use oxshelf_core::repository::Repository;
        let (repo, baseline) = Repository::boot(&config).await?;
        assert_eq!(baseline, Baseline::Installed);
        assert!(
            repo.user_context(1)
                .await?
                .has(oxshelf_core::permissions::Permission::AccessMcp)
        );
        assert_eq!(count(&f, "migrations").await?, 103);
        assert_eq!(
            count(&f, "oxshelf_migrations").await?,
            oxshelf_core::schema::additive_migrations().0.len() as i64
        );
        assert_eq!(Repository::boot(&config).await?.1, Baseline::Existing);
        Ok(())
    }
    .await;
    f.cleanup().await?;
    result
}

#[tokio::test]
async fn aged_registration_survives_pruning_during_a_live_consent() -> Result {
    live(|f, _| async move {
        f.install_oxshelf().await?;
        let store = f.repo.mcp_oauth();
        let client_id = store
            .insert_dcr_client(
                &metadata("old-unconnected-client", &[CALLBACK]),
                NOW - Duration::days(31),
            )
            .await?;
        let pending = store
            .insert_pending(
                &client_id,
                &auth(&["mcp:read"]),
                None,
                NOW + Duration::minutes(5),
                NOW,
            )
            .await?;
        assert_eq!(count(&f, "mcp_grants").await?, 0);
        let prune = || store.prune_expired(NOW, 90, Duration::days(7));
        assert_eq!(prune().await?.clients, 0);
        assert!(store.client_by_id(&client_id).await?.is_some());

        let decide = store.decide_pending(&pending, NOW, |_, _, _| {
            Ok(PendingAction::<()>::Approve {
                approval: approval(1, "aged-client-code"),
                redisplay: None,
            })
        });
        let (pruned, decided) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(prune(), decide)
        })
        .await?;
        assert_eq!(pruned?.clients, 0);
        assert!(decided?.and_then(|decision| decision.approved).is_some());
        assert!(store.find_live_pending(&pending, NOW).await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pruning_releases_orphan_locks_before_waiting_on_another_client() -> Result {
    use sqlx::Connection;

    for orphan_first in [true, false] {
        live(move |f, _| async move {
            f.install_oxshelf().await?;
            let store = f.repo.mcp_oauth();
            let aged = NOW - Duration::days(31);
            let mut ids = [
                store
                    .insert_dcr_client(&metadata("aged-a", &[CALLBACK]), aged)
                    .await?,
                store
                    .insert_dcr_client(&metadata("aged-b", &[CALLBACK]), aged)
                    .await?,
            ];
            ids.sort();
            let [orphan, approving] = if orphan_first {
                ids
            } else {
                let [a, b] = ids;
                [b, a]
            };
            let pending = store
                .insert_pending(
                    &approving,
                    &auth(&["mcp:read"]),
                    None,
                    NOW + Duration::minutes(5),
                    NOW,
                )
                .await?;
            let url = std::env::var("TEST_MYSQL_URL")?;
            let mut observer = sqlx::MySqlConnection::connect(&url).await?;
            let mut blocker = sqlx::MySqlConnection::connect(&url).await?;
            let clients = f.table("mcp_oauth_clients");

            // Block consent on the client before it can lock the pending row.
            // Otherwise pruning may wait on the expiry scan instead of the client.
            let mut gate = blocker.begin().await?;
            let _: String = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {clients} WHERE id=? FOR UPDATE"
            )))
            .bind(&approving)
            .fetch_one(&mut *gate)
            .await?;
            let writer_f = f.clone();
            let writer_pending = pending.clone();
            let writer = tokio::spawn(async move {
                writer_f
                    .repo
                    .mcp_oauth()
                    .decide_pending(&writer_pending, NOW, |_, _, _| {
                        Ok(PendingAction::<()>::Approve {
                            approval: approval(1, "first-grant-code"),
                            redisplay: None,
                        })
                    })
                    .await
            });
            wait_for_query(
                &mut observer,
                &format!("SELECT * FROM {clients} WHERE id=%FOR UPDATE"),
            )
            .await?;

            let check_interleaving = async {
                wait_for_query(
                    &mut observer,
                    &format!("SELECT id FROM {clients} WHERE id=%FOR UPDATE"),
                )
                .await?;
                let visible: bool = sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT EXISTS(SELECT 1 FROM {clients} WHERE id=?)"
                )))
                .bind(&orphan)
                .fetch_one(&mut observer)
                .await?;
                // For the first ordering, the orphan must already be gone even
                // though pruning is still blocked on the approving client.
                assert_eq!(visible, !orphan_first);
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            };
            let (pruned, observed) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(store.prune_expired(NOW, 90, Duration::days(7)), async {
                    let result = check_interleaving.await;
                    gate.commit().await?;
                    result
                })
            })
            .await?;
            observed?;
            assert_eq!(pruned?.clients, 1);
            let (grant, _) = writer
                .await??
                .and_then(|decision| decision.approved)
                .ok_or("approval failed")?;
            assert_eq!(grant.client_id, approving);
            assert!(store.client_by_id(&orphan).await?.is_none());
            assert!(store.client_by_id(&approving).await?.is_some());
            assert!(store.find_live_pending(&pending, NOW).await?.is_none());
            assert_eq!(count(&f, "mcp_grants").await?, 1);
            assert_eq!(count(&f, "mcp_authorization_codes").await?, 1);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

async fn wait_for_query(observer: &mut sqlx::MySqlConnection, pattern: &str) -> Result {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM information_schema.PROCESSLIST WHERE ID<>CONNECTION_ID() AND TIME>=1 AND INFO LIKE ?)"
            ).bind(pattern).fetch_one(&mut *observer).await? {
                break Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await??;
    Ok(())
}
