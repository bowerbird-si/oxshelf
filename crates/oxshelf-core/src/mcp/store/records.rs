use laravel_rust_mcp_oauth::protocol::secret;
use sqlx::FromRow;
use std::fmt;
use time::OffsetDateTime;

/// An opaque credential digest. Debug output never reveals the stored hash.
#[derive(Clone, Eq, PartialEq)]
pub struct Digest(String);

impl Digest {
    /// Hashes a plaintext credential with the MCP protocol's SHA-256 function.
    pub fn of(credential: &str) -> Self {
        Self(secret::digest(credential))
    }

    /// Accepts only canonical lowercase SHA-256 hex.
    pub fn from_hex(hex: String) -> Option<Self> {
        (hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(Self(hex))
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("[redacted]")
    }
}

/// Validated metadata obtained through DCR or a client identifier metadata document.
#[derive(Clone)]
pub struct ClientMetadata {
    /// Public identifier as supplied or issued, without normalization.
    pub client_id: String,
    /// Optional client-supplied display name.
    pub name: Option<String>,
    /// Optional client home page.
    pub client_uri: Option<String>,
    /// Optional logo URL.
    pub logo_uri: Option<String>,
    /// Validated callbacks.
    pub redirect_uris: Vec<String>,
    /// Server-assigned analytics family.
    pub family: String,
}

/// A registration read from the database writer.
#[derive(Clone, FromRow)]
pub struct Client {
    /// Internal row ID.
    pub id: String,
    /// Exact public identifier.
    pub client_id: String,
    /// Registration method, either `cimd` or `dcr`.
    pub registration: String,
    /// Optional client-supplied display name.
    pub name: Option<String>,
    /// Optional client home page.
    pub client_uri: Option<String>,
    /// Optional logo URL.
    pub logo_uri: Option<String>,
    /// Current callbacks. Empty if an identifier document was invalidated.
    #[sqlx(json)]
    pub redirect_uris: Vec<String>,
    /// Server-assigned analytics family.
    pub family: String,
    /// Version of the cached metadata.
    pub metadata_fetched_at: Option<OffsetDateTime>,
    /// When a grant using this client last recorded usage.
    pub last_used_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Client {
    id,
    client_id,
    registration,
    name,
    client_uri,
    logo_uri,
    redirect_uris => (json),
    family,
    metadata_fetched_at,
    last_used_at,
});

/// Redirect and S256 bindings shared by pending requests and issued codes.
#[derive(Clone, FromRow)]
pub struct Authorization {
    /// Exact selected callback.
    pub redirect_uri: String,
    /// Validated S256 challenge.
    pub code_challenge: String,
    /// Requested resource identifier.
    pub resource: Option<String>,
    /// Consented scopes, including offline access if requested.
    #[sqlx(json)]
    pub scopes: Vec<String>,
}
crate::db::row_projection!(Authorization {
    redirect_uri,
    code_challenge,
    resource,
    scopes => (json),
});

/// Authorization waiting for a browser decision.
#[derive(Clone, FromRow)]
pub struct Pending {
    /// Unpredictable approval handle.
    pub id: String,
    /// Internal client row ID.
    #[sqlx(rename = "mcp_oauth_client_id")]
    pub client_id: String,
    /// Opaque state returned to a still-registered callback.
    pub state: Option<String>,
    /// Authorization to approve or deny.
    #[sqlx(flatten)]
    pub authorization: Authorization,
    /// Expiration of this request.
    pub expires_at: OffsetDateTime,
}
crate::db::row_projection!(Pending {
    id,
    client_id => (rename = "mcp_oauth_client_id"),
    state,
    authorization => (flatten),
    expires_at,
});

/// Server-classified client identity captured at consent time.
///
/// ```
/// use oxshelf_core::mcp::{McpClientVerdict, store::GrantIdentity};
/// let identity = GrantIdentity {
///     client_name: "Example agent".into(),
///     client_host: "agent.example.test".into(),
///     client_verdict: McpClientVerdict::Unreviewed,
/// };
/// assert_eq!(identity.client_host, "agent.example.test");
/// ```
#[derive(Clone, Debug, Eq, PartialEq, FromRow, serde::Serialize, serde::Deserialize)]
pub struct GrantIdentity {
    /// Verified name or self-asserted display name.
    pub client_name: String,
    /// Host of the selected callback or the client metadata document.
    pub client_host: String,
    /// Trust classification of the client for the selected callback.
    #[sqlx(try_from = "String")]
    pub client_verdict: crate::mcp::McpClientVerdict,
}
crate::db::row_projection!(GrantIdentity {
    client_name,
    client_host,
    client_verdict => (try_from = String),
});

/// Consent and the digest of a freshly generated authorization code.
pub struct Approval {
    /// OxShelf account that granted consent.
    pub user_id: u32,
    /// Security epoch recorded in the approving browser session.
    pub security_epoch: u64,
    /// Whether that session verified a bound second factor.
    pub mfa_verified: bool,
    /// Client identity for this consent, classified using the selected callback.
    pub identity: GrantIdentity,
    /// Server-assigned analytics family at approval.
    pub family: String,
    /// Authorization code digest.
    pub code_hash: Digest,
    /// Expiration of the authorization code.
    pub expires_at: OffsetDateTime,
}

/// The caller's decision for the currently locked client and authorization.
///
/// ```
/// use oxshelf_core::mcp::store::PendingAction;
/// let decision = PendingAction::<()>::Deny;
/// assert!(matches!(decision, PendingAction::Deny));
/// ```
pub enum PendingAction<Display> {
    /// An approval attempt. The account is checked even when it must review the identity again.
    Approve {
        /// The account and freshly classified identity.
        approval: Approval,
        /// Fresh display to return when the submitted form did not show this exact identity.
        redisplay: Option<Display>,
    },
    /// Consume the request without issuing a grant or code.
    Deny,
}

/// The outcome of checking a browser approval.
pub struct PendingDecision<Display> {
    /// The request whose callback is still registered.
    pub pending: Pending,
    /// The grant and internal authorization code ID, absent on denial.
    pub approved: Option<(Grant, u64)>,
    /// Display classified under the lock when no decision was consumed.
    pub redisplay: Option<Display>,
}

/// A user-approved connection.
#[derive(Clone, FromRow)]
pub struct Grant {
    /// Internal grant ID.
    pub id: String,
    /// Internal client row ID.
    #[sqlx(rename = "mcp_oauth_client_id")]
    pub client_id: String,
    /// OxShelf account ID.
    pub user_id: u32,
    /// Exact approved scope set.
    #[sqlx(json)]
    pub scopes: Vec<String>,
    /// Server-assigned analytics family at approval.
    pub family: String,
    /// When consent was first recorded.
    pub created_at: Option<OffsetDateTime>,
    /// Last recorded use, updated at most once per five minutes.
    pub last_used_at: Option<OffsetDateTime>,
    /// When the connection was revoked, if applicable.
    pub revoked_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Grant {
    id,
    client_id => (rename = "mcp_oauth_client_id"),
    user_id,
    scopes => (json),
    family,
    created_at,
    last_used_at,
    revoked_at,
});

/// The grant and client identity bound to a live access token.
pub struct AuthenticatedMcpGrant {
    /// Connection whose account and scopes must still be checked by the caller.
    pub grant: Grant,
    /// Client registration, used for server-derived attribution.
    pub client: Client,
    /// Consent-time identity, absent for grants created before snapshotting.
    pub identity: Option<GrantIdentity>,
    /// Effective scopes of this access token, which may be narrower than the grant.
    pub scopes: Vec<String>,
    /// The sole retained callback, if unambiguous and the grant has no identity snapshot.
    pub redirect_uri: Option<String>,
}

/// A connected application shown to the account owner, active or revoked.
pub struct Connection {
    /// The account's grant.
    pub grant: Grant,
    /// The client registration.
    pub client: Client,
    /// Consent-time identity, absent for grants created before snapshotting.
    pub identity: Option<GrantIdentity>,
    /// The sole retained callback, if unambiguous and the grant has no identity snapshot.
    pub redirect_uri: Option<String>,
}

/// A code row, without the stored digest.
#[derive(FromRow)]
pub struct Code {
    /// Internal code row ID.
    pub id: u64,
    /// Grant approved for this code.
    #[sqlx(rename = "mcp_grant_id")]
    pub grant_id: String,
    /// Bound callback, resource, challenge and scopes.
    #[sqlx(flatten)]
    pub authorization: Authorization,
    /// When the code expires.
    pub expires_at: OffsetDateTime,
    /// When the code was spent, even on validation failure.
    pub used_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Code {
    id,
    grant_id => (rename = "mcp_grant_id"),
    authorization => (flatten),
    expires_at,
    used_at,
});

/// Client and PKCE bindings supplied during a code exchange.
pub struct CodeProof<'a> {
    /// Public client identifier.
    pub client_id: &'a str,
    /// Exact redirect URI sent during authorization.
    pub redirect_uri: &'a str,
    /// Confidential PKCE verifier.
    pub verifier: &'a str,
}

/// A new token pair ready for persistence.
#[derive(Debug)]
pub struct TokenPair {
    /// Digest of the access credential.
    pub access_hash: Digest,
    /// When access expires.
    pub access_expires_at: OffsetDateTime,
    /// Optional refresh digest and expiry, only with offline consent.
    pub refresh: Option<(Digest, OffsetDateTime)>,
    /// A subset of the issuing scopes, or `None` to retain the available scopes.
    pub scopes: Option<Vec<String>>,
}

/// A stored token row. Credential digests are inaccessible to callers.
#[derive(FromRow)]
pub struct Token {
    /// Internal token pair ID.
    pub id: u64,
    /// Grant owning this pair.
    #[sqlx(rename = "mcp_grant_id")]
    pub grant_id: String,
    /// The code that started this token chain, if present.
    #[sqlx(rename = "mcp_authorization_code_id")]
    pub code_id: Option<u64>,
    /// Token-specific scopes. Legacy rows inherit the grant's scopes.
    #[sqlx(json(nullable))]
    pub scopes: Option<Vec<String>>,
    pub(super) access_hash: String,
    pub(super) refresh_hash: Option<String>,
    /// Access expiry.
    pub access_expires_at: OffsetDateTime,
    /// Refresh expiry, if refresh was issued.
    pub refresh_expires_at: Option<OffsetDateTime>,
    /// Internal ID of the most recent successor.
    pub replaced_by_id: Option<u64>,
    /// First rotation timestamp, which anchors the retry window.
    pub rotated_at: Option<OffsetDateTime>,
    /// When this token pair became unusable.
    pub revoked_at: Option<OffsetDateTime>,
    pub(super) created_at: Option<OffsetDateTime>,
    pub(super) updated_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Token {
    id,
    grant_id => (rename = "mcp_grant_id"),
    code_id => (rename = "mcp_authorization_code_id"),
    scopes => (json(nullable)),
    access_hash,
    refresh_hash,
    access_expires_at,
    refresh_expires_at,
    replaced_by_id,
    rotated_at,
    revoked_at,
    created_at,
    updated_at,
});

/// Committed outcome of an authorization code exchange.
#[derive(Debug, Eq, PartialEq)]
pub enum CodeExchange {
    /// No row matched the code digest.
    Missing,
    /// The code was spent already and all its tokens were revoked.
    Replayed,
    /// The code was spent, but validation did not pass.
    Rejected,
    /// A pair was persisted, with this internal token row ID.
    Issued(u64),
}

/// Committed outcome of exchanging a refresh token.
#[derive(Debug, Eq, PartialEq)]
pub enum RefreshExchange {
    /// Another worker changed the rotation state after this worker observed it.
    Contended,
    /// The request failed validation, or the token or grant was unavailable.
    Rejected,
    /// Replay revoked the grant and all its tokens.
    Replayed,
    /// A pair was persisted, with this internal token row ID.
    Issued(u64),
}

/// Counts of directly deleted rows, excluding foreign-key cascades.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Pruned {
    /// Expired browser approvals.
    pub pending: u64,
    /// Expired codes.
    pub codes: u64,
    /// Tokens beyond the retention period.
    pub tokens: u64,
    /// Revoked grants beyond the retention period.
    pub grants: u64,
    /// Stale registrations with no grants or pending requests.
    pub clients: u64,
}
