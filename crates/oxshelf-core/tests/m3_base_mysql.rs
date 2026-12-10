//! M3 token persistence, permissions, listing SQL and committed audit dispatch.

mod common;

use common::{Result, live};
use oxshelf_core::db::{DbPool, QueryBuilder};
use oxshelf_core::{
    DomainError,
    activity::{ActivityDetail, ActivityEvent, ActivityFuture, ActivityListener, ActivityType, IpFormatter},
    api_tokens::{ApiAuthError, ApiTokenRepo},
    config::OxShelfConfig,
    listing::{ListingQuery, ListingSpec},
    models::{EntityKey, EntityType},
    permissions::Permission,
    repository::Repository,
    users::UserInput,
};
use sqlx::AssertSqlSafe;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct AuditProbe {
    repo: Repository,
    recorded: Arc<Mutex<Vec<(&'static str, bool)>>>,
}

impl ActivityListener for AuditProbe {
    fn on_activity<'a>(&'a self, event: &'a ActivityEvent) -> ActivityFuture<'a> {
        Box::pin(async move {
            let committed = self.repo.activity(event.record.id).await.ok().flatten().is_some();
            let kind = ActivityType::all()
                .iter()
                .copied()
                .find(|key| *key == event.record.event);
            if let Some(kind) = kind
                && let Ok(mut recorded) = self.recorded.lock()
            {
                recorded.push((kind, committed));
            }
        })
    }
}

#[tokio::test]
async fn api_token_crud_masks_secrets_and_notifies_after_commit() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let probe = AuditProbe {
            repo: f.repo.clone(),
            recorded: Default::default(),
        };
        let repo = f
            .repo
            .clone()
            .with_auth_options(&config)
            .with_activity_listener(probe.clone());
        let admin = repo.user_context(1).await?;
        let perms = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {perms} (permission_id,role_id) VALUES (20,2),(75,2),(75,3)"
        )))
        .execute(&f.pool)
        .await?;
        let user = |name, email, roles| UserInput {
            name,
            email,
            password: Some("example test password"),
            role_ids: roles,
        };
        let manager_id = repo
            .create_user(&admin, &user("Manager", "manager@example.test", &[2]))
            .await?
            .id;
        let member_id = repo
            .create_user(&admin, &user("Member", "reader@example.test", &[3]))
            .await?
            .id;
        let manager = repo.user_context(manager_id).await?;
        let member = repo.user_context(member_id).await?;

        let tokens = ApiTokenRepo::new(&repo);
        assert!(matches!(
            tokens.create(&admin, 2, "Public", None).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            tokens.create(&manager, 1, "Admin", None).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            tokens.create(&member, manager_id, "Other", None).await,
            Err(DomainError::Forbidden)
        ));
        for (name, expiry) in [
            ("", None),
            (" ", None),
            ("Invalid", Some("2025-02-29")),
            ("Invalid", Some("2099-1-01")),
        ] {
            assert!(matches!(
                tokens.create(&admin, 1, name, expiry).await,
                Err(DomainError::Invalid(_))
            ));
        }

        let created = tokens.create(&admin, 1, &"é".repeat(191), None).await?;
        let id = created.token.id;
        let today = time::OffsetDateTime::now_utc().date();
        assert_eq!(created.token.expires_at.year(), today.year() + 100);
        for value in [&created.token.token_id, &created.secret] {
            assert_eq!(value.len(), 32);
            assert!(value.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        }
        let table = f.table("api_tokens");
        let hash: String =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT secret FROM {table} WHERE id=?")))
                .bind(id)
                .fetch_one(&f.pool)
                .await?;
        assert!(hash.starts_with("$2y$04$"));
        let metadata = format!("{:?}", created.token);
        assert!(!metadata.contains(&hash));
        assert!(!metadata.contains(&created.secret));
        assert_eq!(
            tokens.list_for_user(&admin, 1).await?,
            std::slice::from_ref(&created.token)
        );
        assert_eq!(tokens.find_for_user(&admin, 1, id).await?, created.token);

        let auth = format!("  Token {}:{}  ", created.token.token_id, created.secret);
        assert_eq!(tokens.authenticate_header(Some(&auth)).await?.id(), 1);
        assert!(matches!(
            tokens.find_for_user(&admin, member_id, id).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            tokens.update(&admin, member_id, id, "Wrong owner", None).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            tokens.delete(&admin, member_id, id).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            tokens.list_for_user(&manager, 1).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            tokens.find_for_user(&manager, 1, id).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            tokens.update(&manager, 1, id, "Admin edit", None).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            tokens.delete(&manager, 1, id).await,
            Err(DomainError::Forbidden)
        ));

        let updated = tokens
            .update(&admin, 1, id, "Renamed", Some("2099-01-02"))
            .await?;
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.created_at, created.token.created_at);
        assert!(updated.updated_at.is_some());
        assert_eq!(updated.expires_at.to_string(), "2099-01-02");
        assert_eq!(tokens.authenticate_header(Some(&auth)).await?.id(), 1);
        tokens.delete(&admin, 1, id).await?;
        assert!(matches!(
            tokens.authenticate_header(Some(&auth)).await,
            Err(ApiAuthError::UnknownToken)
        ));

        // Add an entity activity in a separate transaction and publish the committed event.
        let mut tx = DbPool::from(f.pool.clone()).begin_write().await?;
        let ip = IpFormatter::new("10.20.30.40", 2).format();
        let event = repo
            .record_activity_with_ip(
                &mut tx,
                admin.id(),
                ActivityType::PAGE_CREATE,
                ActivityDetail::Entity {
                    key: EntityKey::new(72, EntityType::Page),
                    detail: "Page".into(),
                },
                Some(&ip),
            )
            .await?;
        assert_eq!(event.record.ip, "10.20.x.x");
        assert_eq!(event.record.loggable_id, Some(72));
        assert_eq!(event.record.loggable_type.as_deref(), Some("page"));
        tx.commit().await?;
        repo.notify_activity(&event).await;
        assert_eq!(
            probe
                .recorded
                .lock()
                .map_err(|_| "listener probe poisoned")?
                .as_slice(),
            [
                (ActivityType::USER_CREATE, true),
                (ActivityType::USER_CREATE, true),
                (ActivityType::API_TOKEN_CREATE, true),
                (ActivityType::API_TOKEN_UPDATE, true),
                (ActivityType::API_TOKEN_DELETE, true),
                (ActivityType::PAGE_CREATE, true),
            ]
        );
        let long_name = "é".repeat(250);
        assert!(matches!(
            tokens.create(&admin, 1, &long_name, None).await,
            Err(DomainError::Invalid(_))
        ));
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER TABLE {table} MODIFY name VARCHAR(250) NOT NULL"
        )))
        .execute(&f.pool)
        .await?;
        let long_token = tokens.create(&admin, 1, &long_name, None).await?;
        assert_eq!(long_token.token.name, long_name);
        assert!(matches!(
            tokens.create(&admin, 1, &(long_name + "é"), None).await,
            Err(DomainError::Invalid(_))
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn migrated_public_token_cannot_authenticate() -> Result {
    live(|f| async move {
        let permissions = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {permissions} (permission_id,role_id) VALUES (75,4)"
        )))
        .execute(&f.pool)
        .await?;
        let public = f.repo.public_user().await?;
        assert!(public.is_guest());
        assert!(public.has(Permission::AccessApi));

        let tokens = f.table("api_tokens");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {tokens} (name,token_id,secret,user_id,expires_at) VALUES (?,?,?,?,?)"
        )))
        .bind("Migrated")
        .bind("migratedPublicToken")
        .bind(bcrypt::hash("fixtureSecret", 4)?)
        .bind(public.id())
        .bind("2099-01-01")
        .execute(&f.pool)
        .await?;

        let result = ApiTokenRepo::new(&f.repo)
            .authenticate_header(Some("Token migratedPublicToken:fixtureSecret"))
            .await;
        let Err(error) = result else {
            return Err("public token was authenticated".into());
        };
        assert!(matches!(error, ApiAuthError::NoPermission));
        assert_eq!(error.status_code(), 403);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn token_expiry_uses_app_timezone_not_mysql_session_timezone() -> Result {
    live(|f| async move {
        // Set the time zone on both connections available to this fixture.
        let mut first = f.pool.acquire().await?;
        let mut second = f.pool.acquire().await?;
        for connection in [&mut first, &mut second] {
            sqlx::query("SET SESSION time_zone='-11:00'")
                .execute(&mut **connection)
                .await?;
        }
        drop((first, second));

        let east = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("BCRYPT_ROUNDS", "4"),
            ("APP_TIMEZONE", "Pacific/Kiritimati"),
        ])?;
        let west = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("BCRYPT_ROUNDS", "4"),
            ("APP_TIMEZONE", "Pacific/Niue"),
        ])?;
        let east_repo = f.repo.clone().with_auth_options(&east);
        let west_repo = f.repo.clone().with_auth_options(&west);
        let east_tokens = ApiTokenRepo::new(&east_repo);
        let west_tokens = ApiTokenRepo::new(&west_repo);
        let admin = f.repo.user_context(1).await?;
        let now = jiff::Timestamp::now();
        let east_today = now.to_zoned_datetime(east.app_timezone().clone()).date();
        let db_today: String = sqlx::query_scalar("SELECT CAST(CURRENT_DATE() AS CHAR)")
            .fetch_one(&f.pool)
            .await?;
        assert_ne!(east_today.to_string(), db_today);

        let default_east = east_tokens.create(&admin, 1, "Default east", None).await?;
        let default_west = west_tokens.create(&admin, 1, "Default west", None).await?;
        let east_century = east_today.checked_add(jiff::Span::new().years(100))?;
        let west_century = db_today
            .parse::<jiff::civil::Date>()?
            .checked_add(jiff::Span::new().years(100))?;
        assert_eq!(
            default_east.token.expires_at.to_string(),
            east_century.to_string()
        );
        assert_eq!(
            default_west.token.expires_at.to_string(),
            west_century.to_string()
        );

        let boundary = east_tokens
            .create(&admin, 1, "Boundary", Some(&east_today.to_string()))
            .await?;
        let header = format!("Token {}:{}", boundary.token.token_id, boundary.secret);
        assert!(matches!(
            east_tokens.authenticate_header(Some(&header)).await,
            Err(ApiAuthError::Expired)
        ));
        assert_eq!(west_tokens.authenticate_header(Some(&header)).await?.id(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn listing_filters_total_and_paged_data_with_bound_arguments() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("API_MAX_ITEM_COUNT", "2")])?;
        let spec = ListingSpec {
            fields: &[("id", "r.id"), ("name", "r.display_name")],
            filterable_fields: None,
        };
        let pool = DbPool::from(f.pool.clone());
        let roles = f.table("roles");
        let listing = ListingQuery::parse(
            &config,
            &spec,
            [
                ("count", "20"),
                ("offset", "1"),
                ("sort", "-id"),
                ("filter[id:gte]", "2"),
            ],
        );
        let mut total = QueryBuilder::new(format!("SELECT COUNT(*) FROM {roles} r WHERE 1=1"));
        listing.push_filters(&mut total);
        let total: i64 = total.build_query_scalar().fetch_one(&pool).await?;
        assert_eq!(total, 3);

        let mut rows = QueryBuilder::new(format!("SELECT r.id FROM {roles} r WHERE 1=1"));
        listing.push_filters(&mut rows);
        listing.push_page(&mut rows);
        let data: Vec<u32> = rows.build_query_scalar().fetch_all(&pool).await?;
        assert_eq!(data, [3, 2]);
        Ok(())
    })
    .await
}
