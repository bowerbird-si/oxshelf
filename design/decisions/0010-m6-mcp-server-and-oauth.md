# ADR 0010: M6 MCP Server (OAuth 2.1, Permissions, and Client Attribution)

- **Status:** Accepted
- **Date:** 2026-12-08
- **Linear:** GIN-4911 (parent GIN-4903)

## Context

OxShelf M6 exposes an authenticated Model Context Protocol (MCP) server at `POST <mount>/mcp` so AI
assistants (Claude, ChatGPT, Codex, Cursor, VS Code, MCP Inspector, custom clients) can search,
read, create, edit, and optionally delete wiki content on behalf of a signed-in OxShelf user.

Three constraints shape the design:

1. **OAuth 2.1 and ecosystem crates.** `laravel-rust-mcp-oauth` `0.1` is published on crates.io on
   `laravel-rust` `0.2` and exposes every OAuth 2.1 / MCP authorization rule as pure Rust under
   `laravel_rust_mcp_oauth::protocol::*` plus its SSRF-hardened CIMD fetcher under
   `laravel_rust_mcp_oauth::fetch::*`. Laravel's first-party MCP server PR
   (`laravel/rust-framework#321`) is still open, and the earlier `laravel-rust-mcp` `0.1.3` crate
   pins `laravel-rust = "=0.1.3"` (incompatible with OxShelf's `0.2`). Meanwhile, OxShelf runs on
   its own prefix-aware `sqlx` `Repository`, Axum `WebApp`, `FileSessions` (with MFA + OIDC/SAML2/
   LDAP login), `APP_URL` subpath mounts, and `oxblade` views (ADR 0002, ADR 0004, ADR 0009).
2. **One-way upgrade safety over BookStack `v26.09.3`.** `schema::migrate` recognizes an existing
   BookStack database by checking all 41 baseline tables and the exact 103-row `migrations` ledger.
   M6 MUST NOT modify BookStack's 41 baseline tables or insert non-BookStack rows into `migrations`.
3. **Zero privilege bypass and transparent attribution.** Every MCP tool call must enforce the exact
   same BookStack `JointPermission` / `PermissionApplicator` rules as the REST API (including
   checking `Permission::RevisionViewAll` separately from `PageView`), enforce explicit OAuth scopes
   (`mcp:read` default; `mcp:write` and `mcp:delete` opt-in), reject stale overwrites via optimistic
   `revision_count` checks, and record tamper-proof client/agent attribution ("by agent X on behalf
   of user Y") on revisions and activities.

## Decisions

### 1. Crate integration and Streamable HTTP transport

- OxShelf depends on **`laravel-rust-mcp-oauth = { version = "0.1", default-features = false, features = ["mysql"] }`**
  directly for all OAuth 2.1 / MCP protocol primitives (`protocol::metadata`, `protocol::challenge`,
  `protocol::scope`, `protocol::pkce`, `protocol::redirect_uri`, `protocol::resource`,
  `protocol::cimd`, `protocol::dcr`, `protocol::known_clients`, `protocol::names`,
  `protocol::secret`) and its DNS-pinned HTTPS-only port-443 CIMD document fetcher (`fetch::Documents`,
  `fetch::HttpDocuments`, `fetch::FakeDocuments`).
- OxShelf implements the five OAuth 2.1 persistence tables directly on its prefix-aware `Repository`
  using the exact column contract from `laravel-rust-mcp-oauth`'s `existing-tables.md`
  (`{prefix}mcp_oauth_clients`, `{prefix}mcp_grants`, `{prefix}mcp_authorization_requests`,
  `{prefix}mcp_authorization_codes`, `{prefix}mcp_tokens`) with integer `user_id` referencing
  `{prefix}users(id) ON DELETE CASCADE` and byte-exact collations (`utf8mb4_0900_bin` on MySQL,
  `utf8mb4_nopad_bin` on MariaDB).
- `POST <mount>/mcp` speaks Streamable HTTP JSON-RPC 2.0 (`initialize`, `notifications/initialized`,
  `ping`, `tools/list`, `tools/call`) directly on OxShelf's Axum `WebApp` and is end-to-end tested
  against the official Rust MCP SDK (`rmcp` `3.12` dev-dependency: `StreamableHttpClientTransport`,
  `AuthClient`, `AuthorizationSession`) for both DCR and CIMD flows. When `laravel/rust-framework#321`
  ships on `0.2+`, OxShelf can adopt it behind the same route and domain layer without breaking
  clients or tables.

### 2. Additive schema migrations and one-way `access-mcp` seeding

- `schema::migrate` remains strictly the 41-table, 103-migration BookStack `v26.09.3` baseline.
- `schema::migrate_oxshelf` runs immediately after `schema::migrate` inside `Repository::boot` (and
  is exposed for tests) under the same MySQL/MariaDB advisory lock, tracking OxShelf-only additive
  migrations in `{prefix}oxshelf_migrations` (never modifying BookStack's `migrations` table):
  1. `2026_12_08_000001_add_access_mcp_permission`: inserts `access-mcp` into
     `{prefix}role_permissions` and seeds `{prefix}permission_role` for every role currently holding
     `access-api` (including `admin` on fresh installs and upgraded BookStack roles). Because the
     migration is recorded once in `{prefix}oxshelf_migrations`, later revoking `access-mcp` from a
     role that retains `access-api` is permanent across restarts.
  2. `2026_12_08_000002_create_mcp_oauth_tables`: creates the five `laravel-rust-mcp-oauth`-compatible
     OAuth 2.1 tables prefixed with `DB_TABLE_PREFIX` (byte-exact `utf8mb4_0900_bin` /
     `utf8mb4_nopad_bin` collations, `ON DELETE CASCADE` on `users(id)`).
  3. `2026_12_08_000003_create_mcp_attribution_tables`: creates `{prefix}mcp_revision_attributions`
     (`revision_id INT UNSIGNED PRIMARY KEY` FK -> `{prefix}page_revisions(id) ON DELETE CASCADE`)
     and `{prefix}mcp_activity_attributions` (`activity_id INT UNSIGNED PRIMARY KEY` FK ->
     `{prefix}activities(id) ON DELETE CASCADE`), each storing `grant_id` (`ON DELETE SET NULL`),
     `client_id`, `client_name`, `client_host`, `client_family`, `client_verdict`, and `created_at`.
  4. `2026_12_08_000004_add_mcp_token_scopes` (M6a): adds a nullable scope cap to OxShelf's
     token rows. A narrowed refresh and its successors retain that cap, including grace-window
     retries. Old rows with no cap inherit the original grant's scopes.
  5. `2026_12_08_000004_create_mcp_grant_identities_table`: stores the server-classified name, host,
     and verdict for the selected callback in `{prefix}mcp_grant_identities`. The table references the
     grant with `ON DELETE CASCADE` and leaves the shared grant schema unchanged.
- Existing BookStack tables (`page_revisions`, `activities`, `entities`) are never altered, avoiding
  table-copy DDL locks on large upgrades and preserving 100% compatibility with M0–M5 queries.

### 3. Configuration, discovery, and mount-path rules

- `McpConfig` (parsed by `OxShelfConfig` with strict validation):
  - `MCP_ENABLED` (default `true`; when `false`, discovery, OAuth, and `/mcp` return `404`).
  - `MCP_OAUTH_DCR` (default `true`), `MCP_OAUTH_CIMD` (default `true`).
  - `MCP_OAUTH_ACCESS_TTL` (default `3600` s), `MCP_OAUTH_REFRESH_DAYS` (default `180`),
    `MCP_OAUTH_REFRESH_GRACE` (default `120` s), `MCP_OAUTH_CODE_TTL` (default `300` s),
    `MCP_OAUTH_PENDING_TTL` (default `1800` s), `MCP_OAUTH_METADATA_CACHE_HOURS` (default `24`),
    `MCP_OAUTH_METADATA_MAX_STALE_HOURS` (default `168`), `MCP_OAUTH_RETENTION_DAYS` (default `90`).
  - `MCP_OAUTH_TOKEN_PREFIX` (default `oxshelf_`), `MCP_OAUTH_CLIENT_ID_PREFIX` (default `oxshelf_c_`).
  - Rate limits: `MCP_OAUTH_AUTHORIZATIONS_PER_HOUR` (`60`), `MCP_OAUTH_REGISTRATIONS_PER_HOUR` (`30`),
    `MCP_OAUTH_TOKENS_PER_MINUTE` (`60`), `MCP_OAUTH_APPROVALS_PER_HOUR` (`10`). Actual outbound
    CIMD fetches use a separate per-IP budget with the same authorization limit, shared across
    authorization and consent refreshes.
  - `MCP_ALLOWED_ORIGINS` (optional comma-separated extra browser `Origin` allowlist beyond
    `APP_URL`'s origin).
  - Non-HTTPS `APP_URL` is rejected when `MCP_ENABLED=true` unless `APP_ENV` is `local` or `testing`
    at configuration load and server startup. An unset or blank `APP_ENV` means `production`.
- Discovery documents are built with `laravel_rust_mcp_oauth::protocol::metadata`:
  - `Urls::new(app_url, "/mcp", "/oauth")` derives `issuer`, `resource`, `resource_metadata`
    (`/.well-known/oauth-protected-resource<mount>/mcp`), and OAuth endpoints (`<mount>/oauth/*`).
  - Root router serves `GET /.well-known/oauth-protected-resource<mount>/mcp` (plus
    `/.well-known/oauth-protected-resource` when at root) and
    `GET /.well-known/oauth-authorization-server<mount>` (RFC 8414 §3 path-insertion).

### 4. Scopes, `access-mcp` permission, and authorization boundaries

- Supported scopes (in order): `mcp:read` (default), `mcp:write` (opt-in), `mcp:delete` (opt-in),
  plus `offline_access` (always offered for refresh tokens).
- Unauthenticated `POST /mcp` returns `401 Unauthorized` with
  `WWW-Authenticate: Bearer resource_metadata="...", scope="mcp:read offline_access"` and
  `Cache-Control: no-store`. The 401 challenge NEVER advertises `mcp:write` or `mcp:delete`.
- Every `POST /mcp` request verifies:
  1. `OPTIONS` preflight (204 + `Allow: GET, POST, DELETE, OPTIONS` + strict CORS only for
     allowed origins); `GET`/`DELETE` return `405 Method Not Allowed` with `Allow: POST, OPTIONS`
     (stateless Streamable HTTP server).
  2. Browser `Origin` header check (DNS-rebinding defense): any present `Origin` must exactly match
     `APP_URL`'s origin or `MCP_ALLOWED_ORIGINS`; native clients sending no `Origin` pass.
  3. Bearer access token lookup by SHA-256 hex digest (constant-time, unexpired, unrevoked token and
     unrevoked grant; DB outage returns `503 Service Unavailable` + `Retry-After: 5`, never `401`).
  4. Account eligibility on EVERY request: `!actor.is_guest()`, `actor.user().email_confirmed`,
     `actor.has(Permission::AccessMcp)`, and live MFA enforcement compliance (if any of the user's
     roles has `mfa_enforced = true`, the user must have at least one enrolled MFA method).
  5. Required scope enforcement: base `mcp:read` required on all MCP calls; calling a `mcp:write` or
     `mcp:delete` tool without that scope returns HTTP `403 Forbidden` with
     `WWW-Authenticate: Bearer error="insufficient_scope", scope="<missing>", resource_metadata="..."`
     so OAuth 2.1 clients can initiate step-up authorization.
  6. BookStack domain authorization: every tool calls OxShelf's existing visibility-checked
     `Repository` methods (`JointPermission` / `PermissionApplicator`). `list_page_revisions`,
     `get_page_revision`, and `restore_page_revision` enforce BOTH page view AND
     `Permission::RevisionViewAll` separately.
- Approval page (`GET/POST <mount>/oauth/approve/{id}`) runs inside OxShelf's native session + MFA +
  SSO login gate (`Redirect::intended` brings unauthenticated visitors back after login/MFA), checks
  `can_approve` (`email_confirmed`, `!is_guest()`, `Permission::AccessMcp`, MFA-enrolled if enforced),
  renders `AppVerdict` (`Verified`, `LocalProgram`, `Unreviewed`, `Lookalike` with protected names
  including `"OxShelf"`, `"BookStack"`, `APP_NAME`), sends `Content-Security-Policy: frame-ancestors 'none'`,
  `X-Frame-Options: DENY`, `Cache-Control: private, no-store`, `Referrer-Policy: same-origin`, and
  protects POST decisions (`approve`/`deny`/`switch`) with OxShelf's global CSRF token.
  Callback redirects carry RFC 9207 `iss` and use `Referrer-Policy: no-referrer`.
- Account connection management at `<mount>/my-account/auth` lists active and recently revoked MCP
  grants and allows instant one-click revocation. Admin MFA reset (`DELETE /settings/users/{id}/mfa`)
  also revokes all active MCP grants for the target user, matching session invalidation.

- Consent approval checks current account eligibility and the browser session's security epoch under
  the account row lock. Admin MFA reset advances the epoch and revokes existing MCP grants in one
  transaction. Sessions with older epochs are invalid even on workers that did not see the reset.

### 5. Optimistic concurrency (`expected_revision_count`)

- `PageInput` gains `pub expected_revision_count: Option<u32>`.
- Inside `Repository::update_page_with_location` (and revision restore), after acquiring
  `lock_domain` and locking the page row, if `expected_revision_count` is `Some(expected)` and
  `page.revision_count != expected`, the transaction aborts with
  `DomainError::RevisionConflict` with the expected and actual counts and the locked page's update
  time, without modifying the page or writing a revision.
- The MCP `update_page` and `restore_page_revision` tools require `expected_revision_count` (from a
  prior `get_page` call) and return a structured conflict error containing `current_revision_count`,
  `updated_at`, and `page_id` so the agent must re-read before retrying.

### 6. Server-derived client/agent attribution

- `oxshelf_core::mcp::with_mcp_attribution(McpAttribution, future)` scopes a tokio task-local
  attribution derived strictly from the authenticated OAuth grant and its consent-time identity
  (never from tool arguments). The connected-apps screen uses the same snapshot. Legacy grants
  without a snapshot fall back to the registration and, when available, the original callback.
- Inside `insert_revision` and `record_activity`, when `with_mcp_attribution` is active, the same
  database transaction inserts a matching row into `{prefix}mcp_revision_attributions` /
  `{prefix}mcp_activity_attributions`.
- Attribution formatting distinguishes trust levels so unverified or look-alike clients cannot spoof
  verified assistant names:
  - `Verified`: `"by <Verified Name> on behalf of <User>"` (e.g. `"by Claude on behalf of Alice"`)
  - `LocalProgram`: `"by <Claimed Name> (local program) on behalf of <User>"`
  - `Unreviewed`: `"by <host> (unverified, claimed '<Claimed>') on behalf of <User>"`
  - `Lookalike`: `"by <host> (unverified look-alike) on behalf of <User>"`
- `Revision`, `RevisionMeta`, MCP revision tools, and BookStack's web revisions list
  (`resources/views/pages/revisions.blade.html`) surface this attribution alongside the user author.

## Consequences

- Zero path or git dependencies: `laravel-rust-mcp-oauth` `0.1` is consumed from crates.io, matching
  OxShelf's locked dependency versions with zero new `deny.toml` skips.
- Existing BookStack databases upgrade cleanly one-way without altering any of the 41 BookStack
  tables or BookStack's `migrations` table.
- Full end-to-end wire interoperability with official MCP clients (`rmcp 3.12`) is verified in CI
  against live MariaDB 10.6.
