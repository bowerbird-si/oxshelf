//! Writer-backed OAuth persistence. Only SHA-256 digests cross the SQL boundary.

mod records;

pub use records::*;

use crate::db::DbConn;
use laravel_rust_mcp_oauth::protocol::{pkce, redirect_uri, secret};
use sqlx::{AssertSqlSafe, types::Json};
use std::collections::{BTreeMap, BTreeSet};
use subtle::ConstantTimeEq;
use time::{Duration, OffsetDateTime};
use ulid::Ulid;

use crate::{
    DomainError, DomainResult, permissions::Permission, repository::Repository, settings::SettingsRepo,
};

const CLIENT: &str = "mcp_oauth_clients";
const GRANT: &str = "mcp_grants";
const IDENTITY: &str = "mcp_grant_identities";
const PENDING: &str = "mcp_authorization_requests";
const CODE: &str = "mcp_authorization_codes";
const TOKEN: &str = "mcp_tokens";
const USAGE_INTERVAL: Duration = Duration::minutes(5);
const STORED_TICK: Duration = Duration::microseconds(1);

/// OAuth operations over the same writer and namespace as the wiki repository.
///
/// ```
/// use oxshelf_core::{mcp::McpOAuthStore, repository::Repository};
/// fn oauth(repo: &Repository) -> McpOAuthStore<'_> {
///     repo.mcp_oauth()
/// }
/// ```
#[derive(Clone, Copy)]
pub struct McpOAuthStore<'a> {
    repo: &'a Repository,
}

impl Repository {
    /// Returns an OAuth store over this repository's writer.
    pub fn mcp_oauth(&self) -> McpOAuthStore<'_> {
        McpOAuthStore { repo: self }
    }
}

impl McpOAuthStore<'_> {
    fn table(self, suffix: &str) -> String {
        self.repo.table(suffix)
    }

    /// Looks up a registration by its byte-exact public identifier.
    pub async fn find_client(&self, id: &str) -> sqlx::Result<Option<Client>> {
        self.public_client_on(&mut self.repo.pool.acquire().await?, id, false)
            .await
    }

    /// Looks up a registration by its internal ID.
    pub async fn client_by_id(&self, id: &str) -> sqlx::Result<Option<Client>> {
        self.client_on(&mut self.repo.pool.acquire().await?, id, false)
            .await
    }

    async fn public_client_on(&self, db: &mut DbConn, id: &str, lock: bool) -> sqlx::Result<Option<Client>> {
        let table = self.table(CLIENT);
        let lock = if lock { " FOR UPDATE" } else { "" };
        // The additive schema gives this unique index an exact, no-pad
        // collation on every engine. Keep it usable for row locks.
        Ok(crate::db::query_as::<Client>(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE client_id=?{lock}"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .filter(|client| client.client_id.as_bytes() == id.as_bytes()))
    }

    async fn client_on(&self, db: &mut DbConn, id: &str, lock: bool) -> sqlx::Result<Option<Client>> {
        let table = self.table(CLIENT);
        let lock = if lock { " FOR UPDATE" } else { "" };
        crate::db::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE id=?{lock}")))
            .bind(id)
            .fetch_optional(&mut *db)
            .await
    }

    /// Inserts a registration or refreshes it using the observation from before the fetch.
    ///
    /// If another fetch or invalidation changed the version, only callbacks present
    /// in both documents survive. A DCR registration cannot be overwritten by CIMD.
    pub async fn upsert_or_refresh_cimd_client(
        &self,
        observed: Option<&Client>,
        metadata: &ClientMetadata,
        now: OffsetDateTime,
    ) -> sqlx::Result<Option<Client>> {
        let mut tx = self.repo.pool.begin_write().await?;
        // A no-op duplicate-key update serializes first-time writers too. Unlike
        // INSERT IGNORE it does not hide data or constraint errors.
        let inserted = self
            .insert_client(&mut tx, metadata, Registration::Cimd, now)
            .await?;
        let current = self.public_client_on(&mut tx, &metadata.client_id, true).await?;
        let Some(mut client) = current.filter(|client| client.registration == "cimd") else {
            tx.commit().await?;
            return Ok(None);
        };
        if client.id != inserted {
            let previous = client.metadata_fetched_at;
            if observed.is_some_and(|seen| seen.id == client.id && seen.metadata_fetched_at == previous) {
                client.name.clone_from(&metadata.name);
                client.client_uri.clone_from(&metadata.client_uri);
                client.logo_uri.clone_from(&metadata.logo_uri);
                client.redirect_uris.clone_from(&metadata.redirect_uris);
                client.family.clone_from(&metadata.family);
            } else {
                client
                    .redirect_uris
                    .retain(|uri| metadata.redirect_uris.contains(uri));
            }
            client.metadata_fetched_at = Some(next_version(previous, now));
            self.write_metadata(&mut tx, &client, now).await?;
        }
        let stored = self.client_on(&mut tx, &client.id, false).await?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Clears callbacks, creating a tombstone if the identifier has not yet been registered.
    pub async fn invalidate_cimd_client(&self, id: &str, now: OffsetDateTime) -> sqlx::Result<()> {
        let mut tx = self.repo.pool.begin_write().await?;
        self.insert_client(
            &mut tx,
            &ClientMetadata {
                client_id: id.to_owned(),
                name: None,
                client_uri: None,
                logo_uri: None,
                redirect_uris: Vec::new(),
                family: "other".to_owned(),
            },
            Registration::Cimd,
            now,
        )
        .await?;
        if let Some(mut client) = self
            .public_client_on(&mut tx, id, true)
            .await?
            .filter(|client| client.registration == "cimd")
        {
            client.redirect_uris.clear();
            client.metadata_fetched_at = Some(next_version(client.metadata_fetched_at, now));
            self.write_metadata(&mut tx, &client, now).await?;
        }
        tx.commit().await
    }

    async fn write_metadata(
        &self,
        db: &mut DbConn,
        client: &Client,
        now: OffsetDateTime,
    ) -> sqlx::Result<()> {
        let table = self.table(CLIENT);
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?, client_uri=?, logo_uri=?, redirect_uris=?, family=?,
             metadata_fetched_at=?, updated_at=? WHERE id=?"
        )))
        .bind(&client.name)
        .bind(&client.client_uri)
        .bind(&client.logo_uri)
        .bind(Json(&client.redirect_uris))
        .bind(&client.family)
        .bind(client.metadata_fetched_at)
        .bind(now)
        .bind(&client.id)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    /// Inserts a DCR registration. Duplicate public identifiers are rejected.
    pub async fn insert_dcr_client(
        &self,
        metadata: &ClientMetadata,
        now: OffsetDateTime,
    ) -> sqlx::Result<String> {
        self.insert_client(
            &mut self.repo.pool.acquire().await?,
            metadata,
            Registration::Dcr,
            now,
        )
        .await
    }

    async fn insert_client(
        &self,
        db: &mut DbConn,
        metadata: &ClientMetadata,
        registration: Registration,
        now: OffsetDateTime,
    ) -> sqlx::Result<String> {
        let table = self.table(CLIENT);
        let id = Ulid::new().to_string();
        let (source, fetched_at, conflict) = match registration {
            Registration::Cimd => (
                "cimd",
                Some(now),
                if db.kind().mysql_family() {
                    " ON DUPLICATE KEY UPDATE id=id"
                } else {
                    " ON CONFLICT (client_id) DO NOTHING"
                },
            ),
            Registration::Dcr => ("dcr", None, ""),
        };
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (id, client_id, registration, name, client_uri, logo_uri, redirect_uris,
             family, metadata_fetched_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?){conflict}"
        )))
        .bind(&id).bind(&metadata.client_id).bind(source).bind(&metadata.name).bind(&metadata.client_uri)
        .bind(&metadata.logo_uri).bind(Json(&metadata.redirect_uris)).bind(&metadata.family)
        .bind(fetched_at).bind(now).bind(now).execute(&mut *db).await?;
        Ok(id)
    }

    /// Records client use, writing at most once in a five-minute window.
    pub async fn touch_client(&self, id: &str, now: OffsetDateTime) -> sqlx::Result<()> {
        self.touch_usage(&mut self.repo.pool.acquire().await?, CLIENT, id, now)
            .await
    }

    async fn touch_usage(
        &self,
        db: &mut DbConn,
        suffix: &'static str,
        id: &str,
        now: OffsetDateTime,
    ) -> sqlx::Result<()> {
        let table = self.table(suffix);
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET last_used_at=?, updated_at=? WHERE id=? AND (last_used_at IS NULL OR last_used_at<=?)"
        )))
        .bind(now).bind(now).bind(id).bind(now.saturating_sub(USAGE_INTERVAL)).execute(&mut *db).await?;
        Ok(())
    }

    /// Inserts a short-lived request with an unpredictable approval ID.
    pub async fn insert_pending(
        &self,
        client: &str,
        authorization: &Authorization,
        state: Option<&str>,
        expires_at: OffsetDateTime,
        now: OffsetDateTime,
    ) -> sqlx::Result<String> {
        let id = Ulid::from(rand::random::<u128>()).to_string();
        let table = self.table(PENDING);
        let mut tx = self.repo.pool.begin_write().await?;
        // Acquire the parent before inserting the pending child, as pruning does.
        self.client_on(&mut tx, client, true)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (id, mcp_oauth_client_id, redirect_uri, code_challenge, resource,
             scopes, state, expires_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&id)
        .bind(client)
        .bind(&authorization.redirect_uri)
        .bind(&authorization.code_challenge)
        .bind(&authorization.resource)
        .bind(Json(&authorization.scopes))
        .bind(state)
        .bind(expires_at)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Reads an unexpired pending request from the writer.
    pub async fn find_live_pending(&self, id: &str, now: OffsetDateTime) -> sqlx::Result<Option<Pending>> {
        let table = self.table(PENDING);
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id=? AND expires_at>?"
        )))
        .bind(id)
        .bind(now)
        .fetch_optional(&self.repo.pool)
        .await
    }

    /// Locks a pending request for decision, refusing to redirect to a removed callback.
    ///
    /// Denial consumes the request, while redisplay or an error leaves it untouched.
    /// Approval also requires a live, eligible account and a current session epoch.
    /// The callback receives the effective wiki name under the same lock as consent.
    pub async fn decide_pending<Display>(
        &self,
        id: &str,
        now: OffsetDateTime,
        decide: impl FnOnce(&Pending, &Client, &str) -> sqlx::Result<PendingAction<Display>>,
    ) -> DomainResult<Option<PendingDecision<Display>>> {
        let mut tx = self.repo.pool.begin_write().await?;
        // Serialize with role changes, MFA reset and wiki renames before taking OAuth row locks.
        self.repo.lock_domain(&mut tx).await?;
        let wiki_name = SettingsRepo::new(self.repo).get_on(&mut tx, "app-name").await?;
        let table = self.table(PENDING);
        let client_id: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT mcp_oauth_client_id FROM {table} WHERE id=? AND expires_at>?"
        )))
        .bind(id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(client_id) = client_id else {
            return Ok(None);
        };
        // Registration pruning locks the client before checking its children.
        // Lock the client first, then revalidate the request with a current read.
        let Some(client) = self.client_on(&mut tx, &client_id, true).await? else {
            // The client's FK cascade also removes its pending requests.
            return Ok(None);
        };
        let pending: Option<Pending> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id=? AND expires_at>? FOR UPDATE"
        )))
        .bind(id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(pending) = pending.filter(|pending| pending.client_id == client.id) else {
            return Ok(None);
        };
        let result = if matches_callback(&client, &pending.authorization) {
            let approved = match decide(&pending, &client, wiki_name.as_str().unwrap_or_default())? {
                PendingAction::Approve { approval, redisplay } => {
                    // The domain lock serializes account locks here with MFA reset and deletion.
                    self.check_approver(&mut tx, &approval).await?;
                    if redisplay.is_some() {
                        tx.rollback().await?;
                        return Ok(Some(PendingDecision {
                            pending,
                            approved: None,
                            redisplay,
                        }));
                    }
                    let grant = self.reuse_grant(&mut tx, &pending, &approval, now).await?;
                    let code = self
                        .insert_code(&mut tx, &grant.id, &pending.authorization, &approval, now)
                        .await?;
                    Some((grant, code))
                }
                PendingAction::Deny => None,
            };
            Some(PendingDecision {
                pending,
                approved,
                redisplay: None,
            })
        } else {
            None
        };
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn check_approver(&self, db: &mut DbConn, approval: &Approval) -> DomainResult<()> {
        let id = approval.user_id;
        match self.repo.lock_account(db, id).await {
            Err(DomainError::NotFound) => return Err(DomainError::StaleSession),
            result => {
                result?;
            }
        }
        if self.repo.security_epoch_on(db, id).await? != approval.security_epoch {
            return Err(DomainError::StaleSession);
        }
        let actor = self.repo.user_context_on(db, id).await?;
        let (enrolled, enforced) = self.repo.mfa_requirements_on(db, id).await?;
        let mfa_ok = if enrolled {
            approval.mfa_verified
        } else {
            !enforced
        };
        if actor.is_guest() || !actor.user().email_confirmed || !actor.has(Permission::AccessMcp) || !mfa_ok {
            return Err(DomainError::Forbidden);
        }
        Ok(())
    }

    async fn identity_on(&self, db: &mut DbConn, grant: &str) -> sqlx::Result<Option<GrantIdentity>> {
        let table = self.table(IDENTITY);
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT client_name,client_host,client_verdict FROM {table} WHERE grant_id=?"
        )))
        .bind(grant)
        .fetch_optional(&mut *db)
        .await
    }

    // Both account listing and bearer attribution use the same byte-exact,
    // grant-wide evidence. Never pick an arbitrary callback from a mixed set.
    async fn legacy_callbacks_on(
        &self,
        db: &mut DbConn,
        user_id: u32,
        grant_id: Option<&str>,
    ) -> sqlx::Result<BTreeMap<String, String>> {
        let grants = self.table(GRANT);
        let codes = self.table(CODE);
        let identities = self.table(IDENTITY);
        let redirect = db.kind().exact_text("c.redirect_uri");
        let only_grant = if grant_id.is_some() { "AND g.id=?" } else { "" };
        let mut query = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT g.id, MIN(c.redirect_uri) FROM {grants} g
             JOIN {codes} c ON c.mcp_grant_id=g.id
             LEFT JOIN {identities} i ON i.grant_id=g.id
             WHERE g.user_id=? AND i.grant_id IS NULL {only_grant}
             GROUP BY g.id HAVING COUNT(DISTINCT {redirect})=1"
        )))
        .bind(user_id);
        if let Some(id) = grant_id {
            query = query.bind(id);
        }
        Ok(query.fetch_all(&mut *db).await?.into_iter().collect())
    }

    async fn reuse_grant(
        &self,
        db: &mut DbConn,
        pending: &Pending,
        approval: &Approval,
        now: OffsetDateTime,
    ) -> sqlx::Result<Grant> {
        let grants = self.table(GRANT);
        let scopes = &pending.authorization.scopes;
        // The client lock serializes approvals even when no active grant exists.
        let candidates: Vec<Grant> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {grants} WHERE user_id=? AND mcp_oauth_client_id=? AND revoked_at IS NULL
             ORDER BY id FOR UPDATE"
        )))
        .bind(approval.user_id)
        .bind(&pending.client_id)
        .fetch_all(&mut *db)
        .await?;
        let set: BTreeSet<_> = scopes.iter().collect();
        // Preserve the original identity of each grant, including when a later
        // consent selects a differently classified callback for the same client.
        for grant in candidates {
            if grant.family == approval.family
                && grant.scopes.iter().collect::<BTreeSet<_>>() == set
                && self.identity_on(db, &grant.id).await?.as_ref() == Some(&approval.identity)
            {
                return Ok(grant);
            }
        }
        let id = Ulid::new().to_string();
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {grants} (id, mcp_oauth_client_id, user_id, scopes, family, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(&id)
        .bind(&pending.client_id)
        .bind(approval.user_id)
        .bind(Json(scopes))
        .bind(&approval.family)
        .bind(now)
        .bind(now)
        .execute(&mut *db)
        .await?;
        let identity = self.table(IDENTITY);
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {identity} (grant_id, client_name, client_host, client_verdict) VALUES (?,?,?,?)"
        )))
        .bind(&id)
        .bind(&approval.identity.client_name)
        .bind(&approval.identity.client_host)
        .bind(approval.identity.client_verdict.as_str())
        .execute(&mut *db)
        .await?;
        Ok(Grant {
            id,
            user_id: approval.user_id,
            client_id: pending.client_id.clone(),
            scopes: scopes.clone(),
            family: approval.family.clone(),
            created_at: Some(now),
            last_used_at: None,
            revoked_at: None,
        })
    }

    async fn insert_code(
        &self,
        db: &mut DbConn,
        grant: &str,
        auth: &Authorization,
        approval: &Approval,
        now: OffsetDateTime,
    ) -> sqlx::Result<u64> {
        let table = self.table(CODE);
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (mcp_grant_id, code_hash, redirect_uri, code_challenge, resource, scopes,
             expires_at, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?)"
        )))
        .bind(grant)
        .bind(approval.code_hash.as_str())
        .bind(&auth.redirect_uri)
        .bind(&auth.code_challenge)
        .bind(&auth.resource)
        .bind(Json(&auth.scopes))
        .bind(approval.expires_at)
        .bind(now)
        .bind(now)
        .insert_id(&mut *db)
        .await
    }

    /// Spends a code once, validating the public client, callback and PKCE S256.
    ///
    /// The caller validates resource/scope policy and supplies the hashed token pair in
    /// `issue`. Rejections spend the code, while a database failure rolls back the exchange.
    pub async fn exchange_code(
        &self,
        hash: &Digest,
        proof: CodeProof<'_>,
        now: OffsetDateTime,
        issue: impl FnOnce(&Code, &Grant, &Client) -> Option<TokenPair>,
    ) -> sqlx::Result<CodeExchange> {
        let table = self.table(CODE);
        let grants = self.table(GRANT);
        let hint: Option<(String, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT c.mcp_grant_id, g.mcp_oauth_client_id FROM {table} c
             JOIN {grants} g ON g.id=c.mcp_grant_id WHERE c.code_hash=?"
        )))
        .bind(hash.as_str())
        .fetch_optional(&self.repo.pool)
        .await?;
        let Some((grant_id, client_id)) = hint else {
            return Ok(CodeExchange::Missing);
        };
        let mut tx = self.repo.pool.begin_write().await?;
        // Use the same client -> grant -> code -> token order as consent and FK cascades.
        // Lock the actual client, not the one asserted in the token request.
        let Some(client) = self.client_on(&mut tx, &client_id, true).await? else {
            return Ok(CodeExchange::Missing);
        };
        let grant: Option<Grant> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {grants} WHERE id=? FOR UPDATE"
        )))
        .bind(&grant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(grant) = grant.filter(|grant| grant.client_id == client.id) else {
            return Ok(CodeExchange::Missing);
        };
        let code: Option<Code> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE code_hash=? FOR UPDATE"
        )))
        .bind(hash.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(mut code) = code.filter(|code| code.grant_id == grant.id) else {
            return Ok(CodeExchange::Missing);
        };
        if code.used_at.is_some() {
            // The grant lock serializes with refresh so it cannot insert a successor after the sweep.
            let tokens = self.table(TOKEN);
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {tokens} SET revoked_at=?, updated_at=? WHERE mcp_authorization_code_id=? AND revoked_at IS NULL"
            )))
            .bind(now).bind(now).bind(code.id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(CodeExchange::Replayed);
        }
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET used_at=?, updated_at=? WHERE id=?"
        )))
        .bind(now)
        .bind(now)
        .bind(code.id)
        .execute(&mut *tx)
        .await?;
        code.used_at = Some(now);
        let pair = if grant.revoked_at.is_none()
            && client.client_id.as_bytes() == proof.client_id.as_bytes()
            && code.expires_at > now
            && code.authorization.redirect_uri.as_bytes() == proof.redirect_uri.as_bytes()
            && matches_callback(&client, &code.authorization)
            && pkce::verify(proof.verifier, &code.authorization.code_challenge)
        {
            issue(&code, &grant, &client)
        } else {
            None
        };
        let result = if let Some(pair) =
            pair.and_then(|mut pair| bind_scopes(&mut pair, &code.authorization.scopes).then_some(pair))
        {
            CodeExchange::Issued(
                self.insert_pair(&mut tx, &grant.id, Some(code.id), &pair, now)
                    .await?,
            )
        } else {
            CodeExchange::Rejected
        };
        tx.commit().await?;
        Ok(result)
    }

    async fn active_grant(&self, db: &mut DbConn, id: &str) -> sqlx::Result<Option<Grant>> {
        let table = self.table(GRANT);
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id=? AND revoked_at IS NULL FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await
    }

    async fn insert_pair(
        &self,
        db: &mut DbConn,
        grant: &str,
        code: Option<u64>,
        pair: &TokenPair,
        now: OffsetDateTime,
    ) -> sqlx::Result<u64> {
        let table = self.table(TOKEN);
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (mcp_grant_id, mcp_authorization_code_id, access_hash, access_expires_at,
             refresh_hash, refresh_expires_at, scopes, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )))
        .bind(grant)
        .bind(code)
        .bind(pair.access_hash.as_str())
        .bind(pair.access_expires_at)
        .bind(pair.refresh.as_ref().map(|(hash, _)| hash.as_str()))
        .bind(pair.refresh.as_ref().map(|(_, expiry)| *expiry))
        .bind(pair.scopes.as_ref().map(Json))
        .bind(now)
        .bind(now)
        .insert_id(&mut *db)
        .await
    }

    async fn token_for_digest(&self, digest: &Digest, field: TokenLookup) -> sqlx::Result<Option<Token>> {
        let table = self.table(TOKEN);
        let predicate = match field {
            TokenLookup::Access => "access_hash=?",
            TokenLookup::Refresh => "refresh_hash=?",
            TokenLookup::Either => "access_hash=? OR refresh_hash=?",
        };
        let mut query =
            crate::db::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE {predicate}")))
                .bind(digest.as_str());
        if matches!(field, TokenLookup::Either) {
            query = query.bind(digest.as_str());
        }
        query.fetch_optional(&self.repo.pool).await
    }

    async fn token_on(&self, db: &mut DbConn, id: u64) -> sqlx::Result<Option<Token>> {
        let table = self.table(TOKEN);
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await
    }

    /// Exchanges a refresh token while serializing rotation and revocation on its grant.
    ///
    /// The callback validates requested resource and scope without doing external I/O.
    /// A retry inside the grace interval can replace a successor only if it was never used.
    pub async fn rotate_refresh(
        &self,
        digest: &Digest,
        client_id: &str,
        now: OffsetDateTime,
        refresh_grace_seconds: u32,
        issue: impl FnOnce(&Token, &Grant) -> Option<TokenPair>,
    ) -> sqlx::Result<RefreshExchange> {
        let Some(observed) = self.token_for_digest(digest, TokenLookup::Refresh).await? else {
            return Ok(RefreshExchange::Rejected);
        };
        let mut tx = self.repo.pool.begin_write().await?;
        let Some(grant) = self
            .active_grant(&mut tx, &observed.grant_id)
            .await?
            .filter(|grant| grant.client_id == client_id && offline(&grant.scopes))
        else {
            return Ok(RefreshExchange::Rejected);
        };
        // A successor's FK needs a code lock before the token lock.
        if let Some(code_id) = observed.code_id {
            let codes = self.table(CODE);
            crate::db::query(AssertSqlSafe(format!(
                "SELECT id FROM {codes} WHERE id=? FOR UPDATE"
            )))
            .bind(code_id)
            .fetch_optional(&mut *tx)
            .await?;
        }
        let result = self
            .rotate_on(&mut tx, &observed, &grant, now, refresh_grace_seconds, issue)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn rotate_on(
        &self,
        db: &mut DbConn,
        observed: &Token,
        grant: &Grant,
        now: OffsetDateTime,
        grace: u32,
        issue: impl FnOnce(&Token, &Grant) -> Option<TokenPair>,
    ) -> sqlx::Result<RefreshExchange> {
        let Some(mut token) = self.token_on(db, observed.id).await? else {
            return Ok(RefreshExchange::Rejected);
        };
        if token.refresh_expires_at.is_none_or(|expires| expires <= now)
            || !offline(token.scopes.as_deref().unwrap_or(&grant.scopes))
        {
            return Ok(RefreshExchange::Rejected);
        }
        if token.rotated_at != observed.rotated_at || token.replaced_by_id != observed.replaced_by_id {
            return Ok(RefreshExchange::Contended);
        }
        let table = self.table(TOKEN);
        let successor = if let Some(rotated) = token.rotated_at {
            let elapsed = now - rotated;
            let within = elapsed >= Duration::ZERO && elapsed <= Duration::seconds(grace.into());
            let unused = if within && let Some(id) = token.replaced_by_id {
                self.token_on(db, id).await?.filter(|next| {
                    next.grant_id == grant.id
                        && next.revoked_at.is_none()
                        && next.rotated_at.is_none()
                        && next.updated_at == next.created_at
                })
            } else {
                None
            };
            let Some(successor) = unused else {
                self.revoke_locked(db, &grant.id, now).await?;
                return Ok(RefreshExchange::Replayed);
            };
            // Retries cannot undo narrowing performed by the first rotation.
            let mut scopes = token.scopes.take().unwrap_or_else(|| grant.scopes.clone());
            if let Some(next) = &successor.scopes {
                scopes.retain(|scope| next.contains(scope));
            }
            token.scopes = Some(scopes);
            Some(successor.id)
        } else if token.revoked_at.is_some() {
            // A code replay can revoke a token without rotating it. It must not mint a successor.
            self.revoke_locked(db, &grant.id, now).await?;
            return Ok(RefreshExchange::Replayed);
        } else {
            None
        };
        let available = token.scopes.as_deref().unwrap_or(&grant.scopes);
        let Some(mut pair) = issue(&token, grant) else {
            return Ok(RefreshExchange::Rejected);
        };
        if !bind_scopes(&mut pair, available) {
            return Ok(RefreshExchange::Rejected);
        }
        if let Some(successor) = successor {
            self.revoke_token(db, successor, now).await?;
        } else {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET rotated_at=?, revoked_at=? WHERE id=?"
            )))
            .bind(now)
            .bind(now)
            .bind(token.id)
            .execute(&mut *db)
            .await?;
        }
        let id = self.insert_pair(db, &grant.id, token.code_id, &pair, now).await?;
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET replaced_by_id=?, updated_at=? WHERE id=?"
        )))
        .bind(id)
        .bind(now)
        .bind(token.id)
        .execute(&mut *db)
        .await?;
        Ok(RefreshExchange::Issued(id))
    }

    async fn revoke_token(&self, db: &mut DbConn, id: u64, now: OffsetDateTime) -> sqlx::Result<()> {
        let table = self.table(TOKEN);
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET revoked_at=?, updated_at=? WHERE id=?"
        )))
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    /// Authenticates a live access token and marks its first use for refresh replay detection.
    ///
    /// The caller must enforce live account eligibility and tool scopes before using the grant.
    pub async fn authenticate_access_token(
        &self,
        presented: &str,
        now: OffsetDateTime,
    ) -> sqlx::Result<Option<AuthenticatedMcpGrant>> {
        if !secret::fits(presented) {
            return Ok(None);
        }
        let digest = Digest::of(presented);
        let Some(hint) = self.token_for_digest(&digest, TokenLookup::Access).await? else {
            return Ok(None);
        };
        let mut tx = self.repo.pool.begin_write().await?;
        let Some(grant) = self.active_grant(&mut tx, &hint.grant_id).await? else {
            return Ok(None);
        };
        let Some(token) = self
            .token_on(&mut tx, hint.id)
            .await?
            .filter(|token| live_access(token, now) && hash_eq(&token.access_hash, &digest))
        else {
            return Ok(None);
        };
        let Some(client) = self.client_on(&mut tx, &grant.client_id, false).await? else {
            return Ok(None);
        };
        // Mark even when usage for this grant was just touched by a previous access token.
        if token.updated_at == token.created_at {
            let updated = next_version(token.created_at, now);
            let tokens = self.table(TOKEN);
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {tokens} SET updated_at=? WHERE id=?"
            )))
            .bind(updated)
            .bind(token.id)
            .execute(&mut *tx)
            .await?;
        }
        let identity = self.identity_on(&mut tx, &grant.id).await?;
        let redirect_uri = if identity.is_none() {
            self.legacy_callbacks_on(&mut tx, grant.user_id, Some(&grant.id))
                .await?
                .remove(&grant.id)
        } else {
            None
        };
        let touch_grant = due(grant.last_used_at, now);
        let touch_client = due(client.last_used_at, now);
        if touch_grant {
            self.touch_usage(&mut tx, GRANT, &grant.id, now).await?;
        }
        tx.commit().await?;
        // Never acquire a client write lock while holding a grant lock.
        if touch_client {
            self.touch_client(&client.id, now).await?;
        }
        let scopes = token.scopes.unwrap_or_else(|| grant.scopes.clone());
        Ok(Some(AuthenticatedMcpGrant {
            grant,
            client,
            identity,
            scopes,
            redirect_uri,
        }))
    }

    /// Revokes an active grant and all its tokens, only for the owning account.
    pub async fn revoke_grant(
        &self,
        grant_id: &str,
        user_id: u32,
        now: OffsetDateTime,
    ) -> sqlx::Result<bool> {
        let mut tx = self.repo.pool.begin_write().await?;
        let owns = self
            .active_grant(&mut tx, grant_id)
            .await?
            .is_some_and(|g| g.user_id == user_id);
        if owns {
            self.revoke_locked(&mut tx, grant_id, now).await?;
        }
        tx.commit().await?;
        Ok(owns)
    }

    /// Revokes all active grants for an account and returns the number revoked.
    pub async fn revoke_all_for_user(&self, user_id: u32, now: OffsetDateTime) -> sqlx::Result<u64> {
        let mut tx = self.repo.pool.begin_write().await?;
        let count = self.revoke_all_for_user_on(&mut tx, user_id, now).await?;
        tx.commit().await?;
        Ok(count)
    }

    pub(crate) async fn revoke_all_for_user_on(
        &self,
        db: &mut DbConn,
        user_id: u32,
        now: OffsetDateTime,
    ) -> sqlx::Result<u64> {
        let table = self.table(GRANT);
        let ids: Vec<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE user_id=? AND revoked_at IS NULL ORDER BY id FOR UPDATE"
        )))
        .bind(user_id)
        .fetch_all(&mut *db)
        .await?;
        for id in &ids {
            self.revoke_locked(db, id, now).await?;
        }
        Ok(ids.len() as u64)
    }

    /// Applies RFC 7009 revocation only to a live credential owned by this internal client ID.
    ///
    /// A route must return the same response for a missing token, a client mismatch and a revocation.
    pub async fn revoke_live_token_grant(
        &self,
        digest: &Digest,
        client_internal_id: &str,
        now: OffsetDateTime,
    ) -> sqlx::Result<()> {
        let Some(hint) = self.token_for_digest(digest, TokenLookup::Either).await? else {
            return Ok(());
        };
        let mut tx = self.repo.pool.begin_write().await?;
        if self
            .active_grant(&mut tx, &hint.grant_id)
            .await?
            .is_some_and(|grant| grant.client_id == client_internal_id)
            && self.token_on(&mut tx, hint.id).await?.is_some_and(|token| {
                token.revoked_at.is_none()
                    && ((token.access_expires_at > now && hash_eq(&token.access_hash, digest))
                        || (token.refresh_expires_at.is_some_and(|expiry| expiry > now)
                            && token
                                .refresh_hash
                                .as_deref()
                                .is_some_and(|hash| hash_eq(hash, digest))))
            })
        {
            self.revoke_locked(&mut tx, &hint.grant_id, now).await?;
        }
        tx.commit().await
    }

    async fn revoke_locked(&self, db: &mut DbConn, grant: &str, now: OffsetDateTime) -> sqlx::Result<()> {
        let table = self.table(GRANT);
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET revoked_at=?, updated_at=? WHERE id=?"
        )))
        .bind(now)
        .bind(now)
        .bind(grant)
        .execute(&mut *db)
        .await?;
        let table = self.table(TOKEN);
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET revoked_at=?, updated_at=? WHERE mcp_grant_id=? AND revoked_at IS NULL"
        )))
        .bind(now)
        .bind(now)
        .bind(grant)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    /// Lists an account's active and retained revoked connections.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
    /// let connections = repo.mcp_oauth().connections(1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connections(&self, user_id: u32) -> sqlx::Result<Vec<Connection>> {
        let mut tx = self.repo.pool.begin_write().await?;
        let table = self.table(GRANT);
        let grants: Vec<Grant> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE user_id=? ORDER BY revoked_at IS NOT NULL, COALESCE(last_used_at, created_at){}, id", self.repo.kind().desc()
        )))
        .bind(user_id).fetch_all(&mut *tx).await?;
        let mut callbacks = self.legacy_callbacks_on(&mut tx, user_id, None).await?;
        let mut connections = Vec::with_capacity(grants.len());
        for grant in grants {
            if let Some(client) = self.client_on(&mut tx, &grant.client_id, false).await? {
                let identity = self.identity_on(&mut tx, &grant.id).await?;
                connections.push(Connection {
                    redirect_uri: callbacks.remove(&grant.id),
                    grant,
                    client,
                    identity,
                });
            }
        }
        tx.commit().await?;
        Ok(connections)
    }

    /// Prunes expired approvals/codes, retained tokens and grants, and unused registrations.
    ///
    /// A code with live descendants is kept so code replay can still revoke them.
    /// Active grants are never pruned based on age. Counts exclude FK cascades.
    pub async fn prune_expired(
        &self,
        now: OffsetDateTime,
        retention_days: u32,
        cimd_retention: Duration,
    ) -> sqlx::Result<Pruned> {
        let pending = self.table(PENDING);
        let codes = self.table(CODE);
        let tokens = self.table(TOKEN);
        let grants = self.table(GRANT);
        let clients = self.table(CLIENT);
        let cutoff = now.saturating_sub(Duration::days(retention_days.into()));
        let mut counts = Pruned {
            pending: self
                .prune_by_id::<String>(&pending, "expires_at<=?", &[now])
                .await?,
            tokens: self
                .prune_by_id::<u64>(
                    &tokens,
                    "access_expires_at<=? AND (refresh_expires_at IS NULL OR refresh_expires_at<=?)",
                    &[cutoff, cutoff],
                )
                .await?,
            codes: self
                .prune_by_id::<u64>(
                    &codes,
                    &format!(
                        "expires_at<=? AND NOT EXISTS
                      (SELECT 1 FROM {tokens} t WHERE t.mcp_authorization_code_id={codes}.id)"
                    ),
                    &[now],
                )
                .await?,
            grants: self
                .prune_by_id::<String>(&grants, "revoked_at<=?", &[cutoff])
                .await?,
            ..Default::default()
        };
        let dcr_cutoff = now.saturating_sub(Duration::days(30));
        let cimd_cutoff = now.saturating_sub(cimd_retention);
        let aged =
            "(registration='dcr' AND created_at<=?) OR (registration='cimd' AND metadata_fetched_at<=?)";
        let candidates: Vec<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {clients} WHERE {aged} ORDER BY id"
        )))
        .bind(dcr_cutoff)
        .bind(cimd_cutoff)
        .fetch_all(&self.repo.pool)
        .await?;
        for id in candidates {
            // Lock in the same order as consent, and release child-index gap
            // locks before waiting on a different client.
            let mut tx = self.repo.pool.begin_write().await?;
            let eligible: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {clients} WHERE id=? AND ({aged}) FOR UPDATE"
            )))
            .bind(&id)
            .bind(dcr_cutoff)
            .bind(cimd_cutoff)
            .fetch_optional(&mut *tx)
            .await?;
            if eligible.is_some() {
                let mut in_use = false;
                for child in [&grants, &pending] {
                    let exists: Option<i32> = crate::db::query_scalar(AssertSqlSafe(format!(
                        "SELECT 1 FROM {child} WHERE mcp_oauth_client_id=? LIMIT 1 FOR UPDATE"
                    )))
                    .bind(&id)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if exists.is_some() {
                        in_use = true;
                        break;
                    }
                }
                if !in_use {
                    counts.clients +=
                        crate::db::query(AssertSqlSafe(format!("DELETE FROM {clients} WHERE id=?")))
                            .bind(&id)
                            .execute(&mut *tx)
                            .await?
                            .rows_affected();
                }
            }
            tx.commit().await?;
        }
        Ok(counts)
    }

    async fn prune_by_id<T: crate::db::Bind + crate::db::Decode + Clone + Send>(
        &self,
        table: &str,
        predicate: &str,
        timestamps: &[OffsetDateTime],
    ) -> sqlx::Result<u64> {
        // Find candidates without taking range locks on expiry indexes. Consent
        // and token rotation lock by primary key, then update secondary indexes.
        // Lock in that same order and recheck expiry in the delete statement.
        let mut cursor: Option<T> = None;
        let mut removed = 0;
        loop {
            let after = if cursor.is_some() { " AND id>?" } else { "" };
            let mut list = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT id FROM {table} WHERE ({predicate}){after} ORDER BY id LIMIT 250"
            )));
            for &timestamp in timestamps {
                list = list.bind(timestamp);
            }
            if let Some(after) = &cursor {
                list = list.bind(after);
            }
            let ids: Vec<T> = list.fetch_all(&self.repo.pool).await?;
            let Some(last) = ids.last() else { break };
            cursor = Some(last.clone());
            for id in ids {
                let mut delete = crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {table} WHERE id=? AND ({predicate})"
                )))
                .bind(id);
                for &timestamp in timestamps {
                    delete = delete.bind(timestamp);
                }
                removed += delete.execute(&self.repo.pool).await?.rows_affected();
            }
        }
        Ok(removed)
    }
}

enum Registration {
    Cimd,
    Dcr,
}

enum TokenLookup {
    Access,
    Refresh,
    Either,
}

fn matches_callback(client: &Client, auth: &Authorization) -> bool {
    client
        .redirect_uris
        .iter()
        .any(|registered| redirect_uri::matches(registered, &auth.redirect_uri))
}

fn offline(scopes: &[String]) -> bool {
    scopes.iter().any(|scope| scope == "offline_access")
}

fn due(last: Option<OffsetDateTime>, now: OffsetDateTime) -> bool {
    last.is_none_or(|last| last <= now.saturating_sub(USAGE_INTERVAL))
}

fn next_version(previous: Option<OffsetDateTime>, now: OffsetDateTime) -> OffsetDateTime {
    previous.map_or(now, |previous| now.max(previous.saturating_add(STORED_TICK)))
}

fn live_access(token: &Token, now: OffsetDateTime) -> bool {
    token.revoked_at.is_none() && token.access_expires_at > now
}

fn hash_eq(stored: &str, digest: &Digest) -> bool {
    bool::from(stored.as_bytes().ct_eq(digest.as_str().as_bytes()))
}

fn bind_scopes(pair: &mut TokenPair, available: &[String]) -> bool {
    let scopes = pair.scopes.get_or_insert_with(|| available.to_vec());
    scopes.iter().all(|scope| available.contains(scope)) && (pair.refresh.is_none() || offline(scopes))
}
