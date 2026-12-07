//! Live MariaDB/MySQL integration tests for OxShelf M5-base access foundation:
//! GroupSyncService, SocialAccountRepo, MfaValueRepo (legacy BookStack upgrade + concurrent
//! single-use backup code spend + TOTP replay counter), RegistrationService, LoginService,
//! and MFA-verified session restore.

mod common;

use common::{Result, live};
use oxshelf_core::{
    access::{
        AccessError, ExternalRegistrationInput, LoginOutcome, LoginService, RegistrationService,
        StoppedAuthReason,
        group_sync::GroupSyncService,
        mfa::{
            BackupCodeService, MfaError, MfaMethod, MfaRowFormat, MfaSession, MfaSessionState, MfaValueRepo,
            OXSHELF_MFA_V1_PREFIX, SessionRotation,
        },
        social::SocialAccountRepo,
    },
    activity::ActivityType,
    config::{AppKey, OxShelfConfig},
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::json;
use sqlx::AssertSqlSafe;

// Real PHP 8.5 openssl_encrypt("AES-256-CBC") + hash_hmac("sha256") + serialize() fixtures.
const FIXTURE_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const PHP_TOTP_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoidGVWN2xrWGxRWHczXC9hS0dZRnRHazcxOEg2Y0dEWk5LdHpBem1aQjlJZUU9IiwibWFjIjoiOGE3NTc5NGRlNWU0YTRlYTY5YjM5ZDliOWY0M2ZlM2IzMmY1OTk3MmY2ODQ3ZjY4MzViYzk4ZWYzOWNmMmM3NiIsInRhZyI6IiJ9";
const PHP_CODES_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoiQVk1NmRsNVJcL0t4bE9KT2p5ZjErTXBZTEJoUDZZT0lrY0xCQ28zQmZsOUMyaHp5WUQ5M2xDb2hwU1g5cEpHWHRBdnVZa21xMFJPM00rQ0lod1d5S3ExT1JHQkVycmVUSlVYQXdwdUVOUnp2aVBSb3hRZUJWVVZGMnQrbnVYYnY3IiwibWFjIjoiNDIzMGRjMTFhNmRiZTU0OWIwOGI4MWYwZTZiMmI0YjdlYWQ0MmVjMTMzNTNiNGI3NDViZmQ5OTM0NGVlMTIyMiIsInRhZyI6IiJ9";

#[tokio::test]
async fn group_sync_escaped_commas_strict_equality_detach_and_default_role() -> Result {
    live(|f| async move {
        let db_version: String = sqlx::query_scalar("SELECT VERSION()").fetch_one(&f.pool).await?;
        eprintln!("m5_base_access_mysql running against DB version: {db_version}");

        let cfg = OxShelfConfig::from_pairs([("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let admin = repo.user_context(1).await?;

        let default_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Default Member",
                    external_auth_id: "default-member-only",
                    ..Default::default()
                },
            )
            .await?;
        let comma_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Comma Group",
                    external_auth_id: r"Wiki\,Admins",
                    ..Default::default()
                },
            )
            .await?;
        let spaced_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Spaced External",
                    external_auth_id: "Wiki Admins",
                    ..Default::default()
                },
            )
            .await?;
        let numeric_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Numeric Ten",
                    external_auth_id: "10",
                    ..Default::default()
                },
            )
            .await?;
        let multi_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Multi External",
                    external_auth_id: "Editors, Writers",
                    ..Default::default()
                },
            )
            .await?;
        let fallback_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Team Lead",
                    external_auth_id: "",
                    ..Default::default()
                },
            )
            .await?;

        SettingsRepo::new(&repo)
            .set("registration-role", &json!(default_role.id.to_string()))
            .await?;

        let member = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Sync User",
                    email: "sync@example.test",
                    password: Some("sync-user-password"),
                    role_ids: &[numeric_role.id],
                },
            )
            .await?;

        let sync = GroupSyncService::new(&repo);

        // 1. detach_existing = false: adds matched roles while retaining numeric_role.
        // "010" and "1e1" must NOT match external_auth_id="10" (strict byte equality).
        // "Wiki Admins" normalizes to "wiki-admins" and must NOT match spaced_role ("wiki admins").
        // "Wiki,Admins" matches comma_role (Wiki\,Admins).
        // "  Team Lead \t" matches fallback_role via display_name.
        let res = sync
            .sync_user_with_found_groups(
                member.id,
                &[
                    "Wiki,Admins".into(),
                    "Wiki Admins".into(),
                    "010".into(),
                    "1e1".into(),
                    "  Team Lead \t".into(),
                ],
                false,
            )
            .await?;
        assert!(res.matched_role_ids.contains(&comma_role.id));
        assert!(res.matched_role_ids.contains(&fallback_role.id));
        assert!(!res.matched_role_ids.contains(&spaced_role.id));
        assert!(!res.matched_role_ids.contains(&numeric_role.id));
        assert!(res.assigned_role_ids.contains(&numeric_role.id));
        assert!(res.assigned_role_ids.contains(&comma_role.id));
        assert!(res.assigned_role_ids.contains(&fallback_role.id));

        // 2. detach_existing = true: replaces with matched roles PLUS default registration role.
        let res = sync
            .sync_user_with_found_groups(member.id, &["Writers".into()], true)
            .await?;
        assert_eq!(res.matched_role_ids, vec![multi_role.id]);
        let mut expected = vec![default_role.id, multi_role.id];
        expected.sort_unstable();
        assert_eq!(res.assigned_role_ids, expected);
        let ctx = repo.user_context(member.id).await?;
        assert_eq!(ctx.role_ids(), expected.as_slice());

        // 3. detach_existing = true with no matches still attaches default registration role.
        let res = sync
            .sync_user_with_found_groups(member.id, &["unmatched-group".into()], true)
            .await?;
        assert!(res.matched_role_ids.is_empty());
        assert_eq!(res.assigned_role_ids, vec![default_role.id]);

        // 4. Removing admin role from the last admin succeeds (BookStack parity), flags removed_last_admin, and audits.
        let res = sync.sync_user_with_found_groups(1, &[], true).await?;
        assert!(res.removed_last_admin);
        let activities = f.table("activities");
        let audit_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {activities} WHERE type=? AND user_id=1 AND detail LIKE ?"
        )))
        .bind(ActivityType::USER_UPDATE)
        .bind("%group sync removed last admin role%")
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(audit_count, 1);

        // 5. A system role configured as the default registration role (e.g. imported from
        // BookStack) is never attached by group sync, matching standard/external registration.
        let roles_table = f.table("roles");
        let admin_role_id: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles_table} WHERE system_name='admin'"
        )))
        .fetch_one(&f.pool)
        .await?;
        SettingsRepo::new(&repo)
            .set("registration-role", &json!(admin_role_id.to_string()))
            .await?;
        let res = sync
            .sync_user_with_found_groups(member.id, &["unmatched-group".into()], true)
            .await?;
        assert!(res.assigned_role_ids.is_empty());
        assert!(!res.granted_admin);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn social_account_repo_strict_mysql_insert_lookup_and_detach() -> Result {
    live(|f| async move {
        let cfg = OxShelfConfig::from_pairs([("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let admin = repo.user_context(1).await?;

        let alice = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Alice Social",
                    email: "alice.social@example.test",
                    password: Some("alice-password-1"),
                    role_ids: &[],
                },
            )
            .await?;
        let bob = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Bob Social",
                    email: "bob.social@example.test",
                    password: Some("bob-password-1"),
                    role_ids: &[],
                },
            )
            .await?;
        let alice_ctx = repo.user_context(alice.id).await?;
        let bob_ctx = repo.user_context(bob.id).await?;

        let social = SocialAccountRepo::new(&repo);

        // Strict MySQL insert writes avatar = '' explicitly and normalizes driver name.
        let attached = social
            .attach(&alice_ctx, alice.id, "  GitHub ", "GH-CaseSensitive-42")
            .await?;
        assert_eq!(attached.user_id, alice.id);
        assert_eq!(attached.driver, "github");
        assert_eq!(attached.driver_id, "GH-CaseSensitive-42");
        assert_eq!(attached.avatar, "");
        assert_eq!(
            attached.log_descriptor(&alice),
            format!("github; ({}) Alice Social", alice.id)
        );

        // Exact byte match on driver_id, case-insensitive normalized driver.
        assert_eq!(
            social
                .find_by_driver_id("GITHUB", "GH-CaseSensitive-42")
                .await?
                .map(|a| a.id),
            Some(attached.id)
        );
        assert!(
            social
                .find_by_driver_id("github", "gh-casesensitive-42")
                .await?
                .is_none()
        );

        // Duplicate attach for same user or another user is rejected.
        assert!(
            social
                .attach(&alice_ctx, alice.id, "github", "GH-CaseSensitive-42")
                .await
                .is_err()
        );
        assert!(
            social
                .attach(&bob_ctx, bob.id, "github", "GH-CaseSensitive-42")
                .await
                .is_err()
        );
        // Non-admin Bob cannot attach or detach Alice's account.
        assert!(social.detach(&bob_ctx, alice.id, "github").await.is_err());

        assert_eq!(social.list_for_user(alice.id).await?.len(), 1);
        assert_eq!(social.detach(&alice_ctx, alice.id, "GITHUB").await?, 1);
        assert!(social.list_for_user(alice.id).await?.is_empty());
        assert!(
            social
                .find_by_driver_id("github", "GH-CaseSensitive-42")
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mfa_legacy_bookstack_fixtures_upgrade_and_replay_protection() -> Result {
    live(|f| async move {
        let key = AppKey::parse(FIXTURE_KEY)?;
        let mfa_repo = MfaValueRepo::new(&f.repo);
        let table = f.table("mfa_values");

        // Seed genuine BookStack Laravel AES-256-CBC + PHP-serialized rows directly.
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (user_id, method, value, created_at, updated_at) VALUES (1, 'totp', ?, NOW(), NOW()), (1, 'backup_codes', ?, NOW(), NOW())"
        )))
        .bind(PHP_TOTP_FIXTURE)
        .bind(PHP_CODES_FIXTURE)
        .execute(&f.pool)
        .await?;

        assert!(mfa_repo.has_any_for_user(1).await?);
        assert_eq!(mfa_repo.count_rows().await?, 2);
        // Reverse-sorted: totp before backup_codes.
        assert_eq!(
            mfa_repo.list_methods_for_user(1).await?,
            vec![MfaMethod::Totp, MfaMethod::BackupCodes]
        );

        // Missing APP_KEY fails closed with EncryptionUnavailable.
        assert!(matches!(
            mfa_repo.get_totp(None, 1).await,
            Err(MfaError::EncryptionUnavailable)
        ));

        // Legacy BookStack rows decrypt seamlessly.
        let (totp, totp_fmt) = mfa_repo
            .get_totp(Some(&key), 1)
            .await?
            .ok_or("missing legacy totp")?;
        assert_eq!(totp_fmt, MfaRowFormat::LegacyLaravel);
        assert_eq!(totp.secret(), "JBSWY3DPEHPK3PXP");
        assert_eq!(totp.last_step, None);

        let (codes, codes_fmt) = mfa_repo
            .get_backup_codes(Some(&key), 1)
            .await?
            .ok_or("missing legacy backup codes")?;
        assert_eq!(codes_fmt, MfaRowFormat::LegacyLaravel);
        assert_eq!(codes.codes().len(), 6);

        // First TOTP step advances replay counter and upgrades row one-way to oxshelf-mfa:v1:.
        assert!(mfa_repo.advance_totp_step(Some(&key), 1, 500).await?);
        let raw_totp: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {table} WHERE user_id=1 AND method='totp'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert!(raw_totp.starts_with(OXSHELF_MFA_V1_PREFIX));

        let (upgraded_totp, upgraded_fmt) = mfa_repo
            .get_totp(Some(&key), 1)
            .await?
            .ok_or("missing upgraded totp")?;
        assert_eq!(upgraded_fmt, MfaRowFormat::OxShelfV1);
        assert_eq!(upgraded_totp.secret(), "JBSWY3DPEHPK3PXP");
        assert_eq!(upgraded_totp.last_step, Some(500));

        // Replay at same or earlier step is rejected; strictly newer step succeeds.
        assert!(!mfa_repo.advance_totp_step(Some(&key), 1, 500).await?);
        assert!(!mfa_repo.advance_totp_step(Some(&key), 1, 499).await?);
        assert!(mfa_repo.advance_totp_step(Some(&key), 1, 501).await?);

        // Consuming a legacy backup code succeeds once, upgrades to oxshelf-mfa:v1:, and rejects replay.
        let remaining = mfa_repo
            .consume_backup_code(Some(&key), 1, "  ABCDE 12345 \t")
            .await?;
        assert_eq!(remaining, Some(5));
        let raw_codes: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {table} WHERE user_id=1 AND method='backup_codes'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert!(raw_codes.starts_with(OXSHELF_MFA_V1_PREFIX));
        assert_eq!(
            mfa_repo
                .consume_backup_code(Some(&key), 1, "abcde-12345")
                .await?,
            None
        );

        // Deletion helpers.
        assert_eq!(mfa_repo.delete_method(1, MfaMethod::Totp).await?, 1);
        assert_eq!(
            mfa_repo.list_methods_for_user(1).await?,
            vec![MfaMethod::BackupCodes]
        );
        assert_eq!(mfa_repo.delete_all_for_user(1).await?, 1);
        assert!(!mfa_repo.has_any_for_user(1).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn concurrent_backup_code_consumption_allows_only_one_spend() -> Result {
    live(|f| async move {
        let key = AppKey::parse(FIXTURE_KEY)?;
        let mfa_repo = MfaValueRepo::new(&f.repo);
        let codes = BackupCodeService::generate_new_set();
        mfa_repo.upsert_backup_codes(Some(&key), 1, &codes).await?;

        // Race two concurrent spends for each of 6 distinct codes across InnoDB FOR UPDATE locks.
        for (idx, code) in codes.iter().take(6).enumerate() {
            let repo_a = f.repo.clone();
            let repo_b = f.repo.clone();
            let key_a = key.clone();
            let key_b = key.clone();
            let code_a = code.clone();
            let code_b = code.clone();

            let (res_a, res_b) = tokio::join!(
                async move {
                    MfaValueRepo::new(&repo_a)
                        .consume_backup_code(Some(&key_a), 1, &code_a)
                        .await
                },
                async move {
                    MfaValueRepo::new(&repo_b)
                        .consume_backup_code(Some(&key_b), 1, &code_b)
                        .await
                }
            );

            let mut winners = 0usize;
            for res in [res_a, res_b] {
                match res {
                    Ok(Some(rem)) => {
                        winners += 1;
                        assert_eq!(rem, 16 - (idx + 1));
                    }
                    Ok(None) => {}
                    Err(MfaError::ConcurrentModification) => {}
                    Err(other) => return Err(other.into()),
                }
            }
            assert_eq!(winners, 1, "backup code {idx} must be spent exactly once");
        }

        let (after, _) = mfa_repo
            .get_backup_codes(Some(&key), 1)
            .await?
            .ok_or("missing backup codes")?;
        assert_eq!(after.codes().len(), 10);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn external_registration_login_gate_and_mfa_session_restore() -> Result {
    live(|f| async move {
        let cfg = OxShelfConfig::from_pairs([("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let admin = repo.user_context(1).await?;

        // Configure a default role with mfa_enforced = true.
        let enforced_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "MFA Enforced Role",
                    mfa_enforced: true,
                    ..Default::default()
                },
            )
            .await?;
        SettingsRepo::new(&repo)
            .set("registration-role", &json!(enforced_role.id.to_string()))
            .await?;
        SettingsRepo::new(&repo)
            .set("registration-restrict", &json!("corp.example.test"))
            .await?;

        let reg = RegistrationService::new(&repo);

        // Domain restriction enforced on external registration.
        assert!(matches!(
            reg.find_or_register("Outsider", "out@evil.test", "ext-out").await,
            Err(AccessError::RegistrationEmailDomainInvalid)
        ));

        // First OIDC login registers user by external_auth_id with email_confirmed = false.
        let first = reg
            .find_or_register("Dana SSO", "dana@corp.example.test", "OIDC-Sub-1")
            .await?;
        assert!(first.created);
        assert_eq!(first.user.external_auth_id, "OIDC-Sub-1");
        assert!(!first.user.email_confirmed);
        assert!(first.confirmation_token.is_some());

        // Subsequent login matches external_auth_id and does NOT overwrite name or email.
        let second = reg
            .find_or_register("Dana Renamed", "other@corp.example.test", "OIDC-Sub-1")
            .await?;
        assert!(!second.created);
        assert_eq!(second.user.id, first.user.id);
        assert_eq!(second.user.name, "Dana SSO");
        assert_eq!(second.user.email, "dana@corp.example.test");

        // Case-sensitive utf8mb4_bin lookup: lowercase external_auth_id does NOT match "OIDC-Sub-1",
        // and reusing Dana's email fails closed with UserExistsDifferentCreds (no email auto-linking!).
        assert!(matches!(
            reg.find_or_register("Imposter", "dana@corp.example.test", "oidc-sub-1")
                .await,
            Err(AccessError::UserExistsDifferentCreds)
        ));

        // Socialite registration writes social_accounts with avatar='' and logs "<driver>; (<id>) <name>".
        let social_reg = reg
            .register_external(ExternalRegistrationInput {
                name: "",
                email: "sam@corp.example.test",
                external_auth_id: None,
                social: Some(("GitHub", "gh-999")),
                email_confirmed: true,
            })
            .await?;
        assert!(social_reg.created);
        assert_eq!(social_reg.user.name, "sam");
        assert!(social_reg.user.email_confirmed);
        assert!(social_reg.confirmation_token.is_none());
        let linked = SocialAccountRepo::new(&repo)
            .find_by_driver_id("github", "gh-999")
            .await?
            .ok_or("missing social link")?;
        assert_eq!(linked.user_id, social_reg.user.id);
        assert_eq!(linked.avatar, "");

        // Shared LoginService gate: rejects public guest account.
        let login = LoginService::new(&repo);
        let public_user = repo.public_user().await?;
        let session_key = b"test-session-csrf-secret-key-0123456789";
        let mut state = MfaSessionState::default();
        assert!(matches!(
            login
                .login(public_user.id(), "standard", &mut state, session_key, 10_000)
                .await,
            Err(AccessError::GuestLoginNotAllowed)
        ));

        // Dana is unconfirmed -> Stopped(AwaitingEmailConfirmation) with session rotation.
        match login
            .login(first.user.id, "oidc", &mut state, session_key, 10_000)
            .await?
        {
            LoginOutcome::Stopped { reason, rotation, .. } => {
                assert_eq!(reason, StoppedAuthReason::AwaitingEmailConfirmation);
                assert_eq!(rotation, SessionRotation::RotateSessionAndCsrf);
            }
            LoginOutcome::Authenticated { .. } => return Err("expected stopped login".into()),
        }

        // Confirm Dana's email -> now NeedsMfaSetup (enforced_role has mfa_enforced=1 and no mfa_values).
        let token = first.confirmation_token.ok_or("expected confirmation token")?;
        assert!(repo.confirm_email(&token).await?);
        let mfa_session = MfaSession::new(&repo);
        assert!(mfa_session.is_required_for_user(first.user.id).await?);
        assert!(mfa_session.is_pending_mfa_setup(first.user.id).await?);

        match login
            .reattempt_login_for(first.user.id, &mut state, session_key, 10_100)
            .await?
        {
            LoginOutcome::Stopped { reason, rotation, .. } => {
                assert_eq!(reason, StoppedAuthReason::NeedsMfaSetup);
                assert_eq!(rotation, SessionRotation::RotateSessionAndCsrf);
            }
            LoginOutcome::Authenticated { .. } => return Err("expected pending MFA setup".into()),
        }

        // Enroll TOTP -> now NeedsMfaVerification, and session_user(id) fails closed without verified marker.
        let key = AppKey::parse(FIXTURE_KEY)?;
        MfaValueRepo::new(&repo)
            .upsert_totp(Some(&key), first.user.id, "JBSWY3DPEHPK3PXP", None)
            .await?;
        assert!(!mfa_session.is_pending_mfa_setup(first.user.id).await?);
        assert!(repo.session_user_with_mfa(first.user.id, false).await?.is_none());

        let pending_fp = match login
            .login(first.user.id, "oidc", &mut state, session_key, 10_200)
            .await?
        {
            LoginOutcome::Stopped {
                reason,
                pending,
                rotation,
                ..
            } => {
                assert_eq!(reason, StoppedAuthReason::NeedsMfaVerification);
                assert_eq!(rotation, SessionRotation::RotateSessionAndCsrf);
                pending.credential_fingerprint
            }
            LoginOutcome::Authenticated { .. } => return Err("expected MFA verification stop".into()),
        };

        // Reattempting with wrong user ID or expired timestamp fails closed.
        assert!(matches!(
            login
                .reattempt_login_for(social_reg.user.id, &mut state, session_key, 10_250)
                .await,
            Err(AccessError::PendingLoginMismatch)
        ));
        let mut expired_state = state.clone();
        assert!(matches!(
            login
                .reattempt_login_for(first.user.id, &mut expired_state, session_key, 15_000)
                .await,
            Err(AccessError::PendingLoginMismatch)
        ));

        // Mark session MFA-verified -> reattempt succeeds with original method "oidc" and audits auth_login!
        assert_eq!(
            state.mark_verified(first.user.id, pending_fp),
            SessionRotation::RotateSessionAndCsrf
        );
        match login
            .reattempt_login_for(first.user.id, &mut state, session_key, 10_300)
            .await?
        {
            LoginOutcome::Authenticated {
                user,
                method,
                rotation,
            } => {
                assert_eq!(user.id(), first.user.id);
                assert_eq!(method, "oidc");
                assert_eq!(rotation, SessionRotation::RotateSessionAndCsrf);
            }
            LoginOutcome::Stopped { .. } => return Err("expected authenticated login".into()),
        }
        assert!(state.pending_login.is_none());
        assert!(repo.session_user_with_mfa(first.user.id, true).await?.is_some());

        let activities = f.table("activities");
        let login_detail: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {activities} WHERE type=? AND user_id=? ORDER BY id DESC LIMIT 1"
        )))
        .bind(ActivityType::AUTH_LOGIN)
        .bind(first.user.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(login_detail, format!("oidc; ({}) Dana SSO", first.user.id));
        Ok(())
    })
    .await
}
