//! Permission-checked API token management and BookStack authorization header verification.

use crate::db::DbConn;
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityType},
    auth::UserContext,
    permissions::Permission,
    repository::Repository,
};
use jiff::{Span, Timestamp, civil, tz::TimeZone};
use rand::distr::{Alphanumeric, SampleString};
use sqlx::{AssertSqlSafe, FromRow};
use time::{Date, Month, OffsetDateTime};

pub(crate) const TOKEN_COLUMNS: &str = "id,name,token_id,user_id,expires_at,created_at,updated_at";
const TOKEN_LENGTH: usize = 32;

static VERIFY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// Public API token metadata. The bcrypt verifier is never part of this type.
#[derive(Clone, Debug, Eq, FromRow, PartialEq)]
pub struct ApiToken {
    /// Row ID used on management routes.
    pub id: u32,
    /// Human-readable token name.
    pub name: String,
    /// Public identifier used in the Authorization header.
    pub token_id: String,
    /// Account that owns the token.
    pub user_id: u32,
    /// Date at whose start the token expires.
    pub expires_at: Date,
    /// When the token was first issued, when present in the database.
    pub created_at: Option<OffsetDateTime>,
    /// When the token metadata was last changed.
    pub updated_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(ApiToken {
    id,
    name,
    token_id,
    user_id,
    expires_at,
    created_at,
    updated_at,
});

/// Newly issued token and its one-time plaintext secret. Not printable.
pub struct CreatedApiToken {
    /// Metadata that may be read again later.
    pub token: ApiToken,
    /// Plaintext credential returned at issuance only.
    pub secret: String,
}

/// Outcome of a failed API authentication attempt.
///
/// ```
/// use oxshelf_core::api_tokens::ApiAuthError;
/// assert_eq!(ApiAuthError::Expired.status_code(), 403);
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub enum ApiAuthError {
    /// The authorization header was absent or blank.
    MissingHeader,
    /// The authorization header did not use the BookStack token scheme.
    BadFormat,
    /// The identifier or its owner could not be found.
    UnknownToken,
    /// The stored verifier did not match the given secret.
    IncorrectSecret,
    /// The token has passed its expiry.
    Expired,
    /// The account has no API access.
    NoPermission,
    /// Cookie authentication permits GET only.
    CookieGetOnly,
    /// The account must confirm its email first.
    AwaitingConfirmation,
    /// All API token bcrypt verification slots are in use.
    TooManyRequests,
    /// An internal error occurred while verifying authorization.
    Internal,
}

impl std::fmt::Display for ApiAuthError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ApiAuthError {}

impl ApiAuthError {
    /// HTTP status for this error.
    pub const fn status_code(&self) -> u16 {
        match self {
            Self::Expired | Self::NoPermission | Self::CookieGetOnly => 403,
            Self::TooManyRequests => 429,
            Self::Internal => 500,
            _ => 401,
        }
    }

    /// BookStack error message, free of supplied credentials and storage diagnostics.
    pub const fn message(&self) -> &'static str {
        match self {
            Self::MissingHeader => "No authorization token found on the request",
            Self::BadFormat => {
                "An authorization token was found on the request but the format appeared incorrect"
            }
            Self::UnknownToken => "No matching API token was found for the provided authorization token",
            Self::IncorrectSecret => "The secret provided for the given used API token is incorrect",
            Self::Expired => "The authorization token used has expired",
            Self::NoPermission => {
                "The owner of the used API token does not have permission to make API calls"
            }
            Self::CookieGetOnly => {
                "Only GET requests are allowed when using the API with cookie-based authentication"
            }
            Self::AwaitingConfirmation => "The email address for the account in use needs to be confirmed",
            Self::TooManyRequests => "Too many API token verification requests",
            Self::Internal => "An error occurred",
        }
    }
}

/// A repository for token management and verification.
///
/// ```
/// use oxshelf_core::{api_tokens::ApiTokenRepo, repository::Repository};
/// # async fn example(repo: &Repository) {
/// let result = ApiTokenRepo::new(repo).authenticate_header(Some("Token id:secret")).await;
/// # let _ = result;
/// # }
/// ```
pub struct ApiTokenRepo<'a>(&'a Repository);

impl<'a> ApiTokenRepo<'a> {
    /// Uses the namespace and authentication policy of the supplied repository.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Creates a token and returns its secret exactly once.
    ///
    /// Accepts up to 250 label characters, subject to the installed schema's
    /// column capacity (191 in the pinned BookStack baseline).
    pub async fn create(
        &self,
        actor: &UserContext,
        user_id: u32,
        name: &str,
        expires_at: Option<&str>,
    ) -> DomainResult<CreatedApiToken> {
        // Check before doing expensive work, then recheck under the shared users/roles lock.
        let mut connection = self.0.pool.acquire().await?;
        self.authorize(&mut connection, actor, user_id, true).await?;
        let (name, expires_at) = self.token_input(&mut connection, name, expires_at).await?;
        drop(connection);

        let secret = random_token();
        let hash = self.0.hash_in_background(&secret).await?;
        let mut tx = self.0.begin_domain().await?;
        let target = self.authorize(&mut tx, actor, user_id, true).await?;
        let mut inserted = None;
        for _ in 0..8 {
            let token_id = random_token();
            match self
                .insert(&mut tx, user_id, name, expires_at, &token_id, &hash)
                .await
            {
                Ok(result) => {
                    let id =
                        u32::try_from(result).map_err(|_| DomainError::Invalid("Invalid API token ID"))?;
                    inserted = Some(id);
                    break;
                }
                Err(sqlx::Error::RowNotFound) => {}
                Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {}
                Err(error) => return Err(error.into()),
            }
        }
        let id = inserted.ok_or(DomainError::Invalid("Could not allocate an API token ID"))?;
        let token = self.find_on(&mut tx, user_id, id).await?;
        let mut event = self
            .0
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::API_TOKEN_CREATE,
                descriptor(&token, &target),
                None,
            )
            .await?;
        token_path(&mut event, &token);
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(CreatedApiToken { token, secret })
    }

    async fn insert(
        &self,
        db: &mut DbConn,
        user_id: u32,
        name: &str,
        expires_at: Date,
        token_id: &str,
        hash: &str,
    ) -> sqlx::Result<u64> {
        let table = self.0.table("api_tokens");
        let conflict = if db.kind().mysql_family() {
            ""
        } else {
            " ON CONFLICT (token_id) DO NOTHING"
        };
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (name,token_id,secret,user_id,expires_at,created_at,updated_at) VALUES (?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP){conflict}"
        )))
        .bind(name).bind(token_id).bind(hash).bind(user_id).bind(expires_at)
        .insert_id(&mut *db).await
    }

    /// Lists metadata for the authorized account, without verifiers.
    pub async fn list_for_user(&self, actor: &UserContext, user_id: u32) -> DomainResult<Vec<ApiToken>> {
        let mut tx = self.0.begin_domain().await?;
        self.authorize(&mut tx, actor, user_id, false).await?;
        let table = self.0.table("api_tokens");
        let tokens = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {TOKEN_COLUMNS} FROM {table} WHERE user_id=? ORDER BY id"
        )))
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(tokens)
    }

    /// Finds one token belonging to the authorized account.
    pub async fn find_for_user(&self, actor: &UserContext, user_id: u32, id: u32) -> DomainResult<ApiToken> {
        let mut tx = self.0.begin_domain().await?;
        self.authorize(&mut tx, actor, user_id, false).await?;
        let token = self.find_on(&mut tx, user_id, id).await?;
        tx.commit().await?;
        Ok(token)
    }

    /// Replaces token name and expiry without changing its credentials.
    pub async fn update(
        &self,
        actor: &UserContext,
        user_id: u32,
        id: u32,
        name: &str,
        expires_at: Option<&str>,
    ) -> DomainResult<ApiToken> {
        let mut tx = self.0.begin_domain().await?;
        let target = self.authorize(&mut tx, actor, user_id, false).await?;
        let (name, expires_at) = self.token_input(&mut tx, name, expires_at).await?;
        let table = self.0.table("api_tokens");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,expires_at=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND user_id=?"
        )))
        .bind(name)
        .bind(expires_at)
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        let token = self.find_on(&mut tx, user_id, id).await?;
        let mut event = self
            .0
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::API_TOKEN_UPDATE,
                descriptor(&token, &target),
                None,
            )
            .await?;
        token_path(&mut event, &token);
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(token)
    }

    /// Revokes an authorized token immediately.
    pub async fn delete(&self, actor: &UserContext, user_id: u32, id: u32) -> DomainResult<()> {
        let mut tx = self.0.begin_domain().await?;
        let target = self.authorize(&mut tx, actor, user_id, false).await?;
        let token = self.find_on(&mut tx, user_id, id).await?;
        let table = self.0.table("api_tokens");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE id=? AND user_id=?"
        )))
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        let mut event = self
            .0
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::API_TOKEN_DELETE,
                descriptor(&token, &target),
                None,
            )
            .await?;
        token_path(&mut event, &token);
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    async fn find_on(&self, db: &mut DbConn, user_id: u32, id: u32) -> DomainResult<ApiToken> {
        let table = self.0.table("api_tokens");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {TOKEN_COLUMNS} FROM {table} WHERE id=? AND user_id=?"
        )))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn authorize(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        user_id: u32,
        creating: bool,
    ) -> DomainResult<UserContext> {
        let actor = self.0.user_context_on(db, actor.id()).await?;
        if actor.is_guest()
            || (creating && !actor.has(Permission::AccessApi))
            || !(actor.has(Permission::UsersManage)
                || (actor.id() == user_id && actor.has(Permission::AccessApi)))
        {
            return Err(DomainError::Forbidden);
        }
        let target = self.0.user_context_on(db, user_id).await?;
        if target.is_guest() || (!actor.is_admin() && target.is_admin()) {
            return Err(DomainError::Forbidden);
        }
        Ok(target)
    }

    async fn token_input<'n>(
        &self,
        db: &mut DbConn,
        name: &'n str,
        expires_at: Option<&str>,
    ) -> DomainResult<(&'n str, Date)> {
        let name = name.trim();
        let length = name.chars().count();
        if !(1..=250).contains(&length) {
            return Err(DomainError::Invalid("API token name must have 1–250 characters"));
        }
        // Some installations have widened this column. Check only for labels beyond
        // the pinned schema's capacity, before a non-strict DB can truncate them.
        if length > 191 {
            let metadata_query = match db.kind() {
                crate::db::DbKind::MySql | crate::db::DbKind::MariaDb => {
                    "SELECT CHARACTER_MAXIMUM_LENGTH >= ? FROM information_schema.COLUMNS WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME=? AND COLUMN_NAME='name'"
                }
                crate::db::DbKind::Postgres => {
                    "SELECT character_maximum_length >= ? FROM information_schema.columns WHERE table_schema=current_schema() AND table_name=? AND column_name='name'"
                }
                crate::db::DbKind::Sqlite => {
                    return Err(DomainError::Invalid(
                        "API token name exceeds the installed database column capacity",
                    ));
                }
            };
            let fits: Option<bool> = crate::db::query_scalar(metadata_query)
                .bind(length as u32)
                .bind(format!("{}api_tokens", self.0.prefix.as_str()))
                .fetch_optional(&mut *db)
                .await?;
            if fits != Some(true) {
                return Err(DomainError::Invalid(
                    "API token name exceeds the installed database column capacity",
                ));
            }
        }
        let expires_at = if let Some(value) = expires_at.map(str::trim).filter(|value| !value.is_empty()) {
            parse_date(value).ok_or(DomainError::Invalid("API token expiry must use YYYY-MM-DD"))?
        } else {
            local_date(Timestamp::now(), &self.0.app_timezone)
                .checked_add(Span::new().years(100))
                .ok()
                .and_then(sql_date)
                .ok_or(DomainError::Invalid("Invalid default API token expiry"))?
        };
        Ok((name, expires_at))
    }

    /// Resolves `Authorization: Token id:secret` to an authorized current principal.
    pub async fn authenticate_header(&self, header: Option<&str>) -> Result<UserContext, ApiAuthError> {
        self.authenticate_header_with_clock(header, Timestamp::now).await
    }

    /// Resolves `Authorization: Token id:secret` at an explicit UTC timestamp `now`, evaluating
    /// token `expires_at` against the local calendar date in the repository's `APP_TIMEZONE`.
    pub async fn authenticate_header_at(
        &self,
        header: Option<&str>,
        now: Timestamp,
    ) -> Result<UserContext, ApiAuthError> {
        self.authenticate_header_with_clock(header, move || now).await
    }

    async fn authenticate_header_with_clock(
        &self,
        header: Option<&str>,
        clock: impl FnOnce() -> Timestamp,
    ) -> Result<UserContext, ApiAuthError> {
        let (id, secret) = parse_header(header)?;
        let table = self.0.table("api_tokens");
        let kind = self.0.kind();
        let exact = kind.exact_text("token_id");
        let (user_id, hash, expires_at): (u32, String, Date) = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT user_id,secret,expires_at FROM {table} WHERE token_id=? AND {exact}={}",
            if kind.mysql_family() {
                "CAST(? AS BINARY)"
            } else {
                "?"
            }
        )))
        .bind(id)
        .bind(id)
        .fetch_optional(&self.0.pool)
        .await
        .map_err(|_| ApiAuthError::Internal)?
        .ok_or(ApiAuthError::UnknownToken)?;
        if secret.is_empty() || secret.len() > 72 || secret.as_bytes().contains(&0) {
            return Err(ApiAuthError::IncorrectSecret);
        }
        let secret = secret.to_owned();
        let permit = admit_verification(&VERIFY_SLOTS)?;
        let valid = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            bcrypt::verify(&secret, &hash).unwrap_or(false)
        })
        .await
        .map_err(|_| ApiAuthError::Internal)?;
        if !valid {
            return Err(ApiAuthError::IncorrectSecret);
        }
        let today = sql_date(local_date(clock(), &self.0.app_timezone)).ok_or(ApiAuthError::Internal)?;
        if expires_at <= today {
            return Err(ApiAuthError::Expired);
        }
        let user = self.0.user_context(user_id).await.map_err(|error| match error {
            DomainError::NotFound => ApiAuthError::UnknownToken,
            _ => ApiAuthError::Internal,
        })?;
        if user.is_guest() || !user.has(Permission::AccessApi) {
            return Err(ApiAuthError::NoPermission);
        }
        if !user.user().email_confirmed
            && self
                .0
                .confirmation_required()
                .await
                .map_err(|_| ApiAuthError::Internal)?
        {
            return Err(ApiAuthError::AwaitingConfirmation);
        }
        Ok(user)
    }
}

fn parse_header(header: Option<&str>) -> Result<(&str, &str), ApiAuthError> {
    let header = header
        .unwrap_or_default()
        .trim_matches([' ', '\t', '\r', '\n', '\0', '\x0b']);
    if header.is_empty() || header == "0" {
        return Err(ApiAuthError::MissingHeader);
    }
    header
        .strip_prefix("Token ")
        .and_then(|value| value.split_once(':'))
        .filter(|(_, secret)| !secret.contains(':'))
        .ok_or(ApiAuthError::BadFormat)
}

fn admit_verification(
    slots: &tokio::sync::Semaphore,
) -> Result<tokio::sync::SemaphorePermit<'_>, ApiAuthError> {
    // No waiting queue. Keep the permit inside the blocking job even if its caller disconnects.
    slots.try_acquire().map_err(|error| match error {
        tokio::sync::TryAcquireError::NoPermits => ApiAuthError::TooManyRequests,
        tokio::sync::TryAcquireError::Closed => ApiAuthError::Internal,
    })
}

fn local_date(now: Timestamp, timezone: &TimeZone) -> civil::Date {
    now.to_zoned_datetime(timezone.clone()).date()
}

fn sql_date(date: civil::Date) -> Option<Date> {
    Date::from_calendar_date(
        i32::from(date.year()),
        Month::try_from(date.month() as u8).ok()?,
        date.day() as u8,
    )
    .ok()
}

fn random_token() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), TOKEN_LENGTH)
}

fn parse_date(value: &str) -> Option<Date> {
    let [a, b, c, d, b'-', e, f, b'-', g, h] = value.as_bytes() else {
        return None;
    };
    if ![a, b, c, d, e, f, g, h].into_iter().all(u8::is_ascii_digit) {
        return None;
    }
    let year = value[..4].parse().ok().filter(|year| *year >= 1000)?;
    let month = Month::try_from(value[5..7].parse::<u8>().ok()?).ok()?;
    Date::from_calendar_date(year, month, value[8..].parse().ok()?).ok()
}

fn descriptor(token: &ApiToken, user: &UserContext) -> ActivityDetail {
    ActivityDetail::Text(format!(
        "({}) {}; User: ({}) {}",
        token.id,
        token.name,
        user.id(),
        user.user().name
    ))
}

fn token_path(event: &mut crate::activity::ActivityEvent, token: &ApiToken) {
    event.related_path = vec![
        "api-tokens".into(),
        token.user_id.to_string(),
        token.id.to_string(),
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OxShelfConfig;

    #[test]
    fn header_rejects_extra_colons() -> Result<(), ApiAuthError> {
        assert_eq!(parse_header(Some("Token id:secret"))?, ("id", "secret"));
        assert!(matches!(
            parse_header(Some("Token id:secret:extra")),
            Err(error @ ApiAuthError::BadFormat) if error.status_code() == 401
        ));
        Ok(())
    }

    #[test]
    fn verification_admission_has_no_waiting_queue() -> Result<(), ApiAuthError> {
        let slots = tokio::sync::Semaphore::new(1);
        let permit = admit_verification(&slots)?;
        assert!(matches!(
            admit_verification(&slots),
            Err(ApiAuthError::TooManyRequests)
        ));
        drop(permit);
        assert!(admit_verification(&slots).is_ok());
        Ok(())
    }

    #[test]
    fn local_date_crosses_midnight_in_the_configured_zone() -> Result<(), Box<dyn std::error::Error>> {
        let instant: Timestamp = "2024-02-28T12:00:00Z".parse()?;
        let east =
            OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_TIMEZONE", "Pacific/Kiritimati")])?;
        let west = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_TIMEZONE", "Pacific/Niue")])?;
        assert_eq!(local_date(instant, east.app_timezone()).to_string(), "2024-02-29");
        assert_eq!(local_date(instant, west.app_timezone()).to_string(), "2024-02-28");
        Ok(())
    }
}
