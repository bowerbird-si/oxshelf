# Threat model

This document describes the security boundaries, threats, and mitigations for `oxshelf` (`security_sensitive = true`), a self-hosted knowledge base and wiki built on Laravel for Rust porting BookStack. Because OxShelf stores private organizational knowledge, accepts untrusted rich-text/Markdown uploads, executes authentication and SSO flows, serves public and private attachments, and exposes REST and MCP endpoints, security invariants must hold from M0 onward.

## 1. Assets and security goals

- **Wiki content confidentiality and authorization:** Shelves, books, chapters, pages, attachments, images, revisions, search terms, and MCP results must enforce BookStack's `joint_permissions` model identically across web routes, search, exports, REST API, and MCP tools.
- **Credentials and secrets:** User password hashes (`$2y$` bcrypt), API token secrets, MFA TOTP secrets and backup codes (`mfa_values`), session identifiers, mail credentials (`MAIL_PASSWORD`), and `APP_KEY` must never leak into logs, error messages, `Debug` output, search indexes, or HTML responses.
- **Database integrity and one-way migration safety:** Schema migrations and prefixed queries (`DB_TABLE_PREFIX`) must prevent SQL injection, preserve `users.external_auth_id` binary collation (`utf8mb4_bin`), and fail safely without corrupting an existing BookStack MySQL/MariaDB database.
- **Browser and host integrity:** Rendered HTML/templates, uploaded media, file-backed cache/sessions, and PDF/ZIP exports must prevent stored XSS, path traversal, SSRF, and decompression or nesting DoS.

## 2. Trust boundaries and entry points

1. **HTTP web, REST API, and MCP requests** (untrusted user input: URLs, query parameters, cookies, bearer tokens, HTML/Markdown bodies, uploaded files, webhook definitions, and subpath-mounted `APP_URL` prefixes).
2. **Database boundary (`oxshelf-core`):** Parameterized `sqlx` queries against MySQL/MariaDB tables with optional `DB_TABLE_PREFIX`. Table prefix configuration comes strictly from trusted environment configuration, validated to an explicit ASCII identifier allowlist before SQL interpolation.
3. **Filesystem boundary (`oxshelf-cache`, `oxshelf-lang`, future media/theme loaders):** Cache files, session files, translation catalogs, and theme overrides must remain strictly confined to their configured root directories.
4. **Outbound network boundary (`oxshelf-mail`, future webhooks/SSO/exports):** SMTP connections must use TLS (`rustls`), never log credentials, and validate header/recipient inputs against CRLF injection.

## 3. Threats and mitigations

### T1. SQL injection via dynamic table prefix or composite-PK queries

- **Risk:** `DB_TABLE_PREFIX` must be interpolated into table names because SQL bind parameters cannot bind identifiers. An unvalidated prefix or ad-hoc string concatenation in queries would allow SQL injection.
- **Mitigation:**
  - Validate `DB_TABLE_PREFIX` strictly against `^[A-Za-z0-9_]*$` (with bounded length) at config load time; reject any other character before any query runs.
  - Use bound `sqlx` parameters for every data value, including composite primary keys `(id, type)` and `(role_id, entity_type, entity_id)`.

### T2. Path traversal and symlink escape in file cache, file sessions, and translation overlays

- **Risk:** Untrusted cache keys, session IDs, locale codes (`../../etc/passwd`), or theme names could escape `storage/framework/cache`, `storage/framework/sessions`, or `lang/` directories, allowing arbitrary file read, overwrite, or deletion.
- **Mitigation:**
  - `oxshelf-cache` hashes cache keys before mapping to disk paths, validates session IDs strictly to safe ASCII alphanumeric/hex characters, refuses symlinks at final cache/session paths (`symlink_metadata`), and writes atomically via temp file + rename within the target directory.
  - `oxshelf-lang` validates locale identifiers and group names against strict safe-character allowlists (`[A-Za-z0-9_-]`), never allowing path separators or `..` segments when resolving base or theme-override catalogs.
  - **Directory trust assumption:** Storage, cache, session, and theme directories (and their ancestor paths) must be owned and writable exclusively by the OxShelf application principal. Pre-existing symlinks placed in ancestor directories by another local user are outside the application boundary.

### T3. Secret leakage in configuration, logs, and errors

- **Risk:** `OxShelfConfig` or `oxshelf-mail` structs implementing derived `Debug` (or returning `sqlx::mysql::MySqlConnectOptions`) could print `DB_PASSWORD`, `MAIL_PASSWORD`, or `APP_KEY` into panic output, logs, or tracing spans.
- **Mitigation:**
  - Redact sensitive fields in custom `Debug` implementations across `OxShelfConfig` and `oxshelf-mail`, and keep raw `MySqlConnectOptions` crate-private behind pool/connection constructors.
  - Typed error enums carry structured failure reasons without echoing passwords, raw tokens, or connection credentials.

### T4. Email header injection and unencrypted transport (`oxshelf-mail`)

- **Risk:** Newlines (`\r`/`\n`) in sender names, subjects, or addresses could inject arbitrary SMTP headers. Misconfigured TLS could silently downgrade credentials or message contents to cleartext over non-loopback networks.
- **Mitigation:**
  - Construct messages through an internal `EmailMessage` value type backed by `lettre`'s typed address/header APIs (rejecting CRLF header injection).
  - Require TLS (`tls`/`smtps` or `starttls`) for all non-loopback SMTP hosts (both authenticated and unauthenticated); plaintext `none` is permitted only for unauthenticated loopback relays (`localhost`, `127.0.0.1`, `::1`).
  - Use `rustls` exclusively (no native OpenSSL dependency).

### T5. Authorization bypass, privilege escalation, and draft/visibility leaks (M1)

- **Risk:** Missing `joint_permissions` joins, stale rows after role removal, mismatched direct vs SQL authorization, missing source `Delete` checks on moves, hidden parent-book slug leaks on `/link/{id}`, or non-admin `UsersManage` users inviting/altering administrators can expose private wiki content or escalate privileges.
- **Mitigation:**
  - `JointPermissionBuilder` and `PermissionApplicator` centralize all entity visibility checks (`entities`, `entity_container_data`, `entity_page_data`, `slug_history`, `page_revisions`, `/link/{id}`, profiles, and recycle bin) using strict `ONLY_FULL_GROUP_BY` `MAX(status)` / `MAX(owner_id)` aggregation.
  - Accounts with zero roles fail closed across both direct checks and SQL queries. Entity-scoped rebuilds delete existing rows for affected composite keys `(entity_type, entity_id)` inside the transaction before reinserting.
  - All 35 scenarios of BookStack's `tests/Permissions/Scenarios/` match 100% between pinned BookStack `v26.09.3` PHP and OxShelf Rust across `func_view`, `query_view`, and all 189 materialized `joint_permissions` rows.
  - Page/chapter moves require source `View`, `Update`, and `Delete` plus destination `Create`; shelf permission copying requires shelf `View` and `RestrictionsManage`; container default-template assignment checks actor visibility; numeric AJAX routes resolve visible scope first (returning `404` for hidden or other-user drafts); public/guest actors are unconditionally excluded from drafts even if `owned_by` matches the public user ID; `/link/{id}` requires parent book visibility.
  - Non-admin user managers cannot invite, edit, or delete administrators and cannot strip roles without `UserRolesManage`. Deleting the `admin`/`public` system roles, the sole admin, or an active registration role is blocked inside the write transaction.

### T6. Credential theft, collation email hijack, session fixation, and stale sessions (M1)

- **Risk:** Collation-equivalent `utf8mb4_unicode_ci` email lookups could deliver password-reset tokens to attacker-controlled mailboxes; compromised sessions could survive password recovery or MFA-enforcement changes; unthrottled auth endpoints invite online brute-forcing or account enumeration via SMTP latency; pending invites could remain redeemable after a password is set.
- **Mitigation:**
  - Passwords use `$2y$` bcrypt (min 8 characters, max 71 bytes for new hashes, 72 bytes for legacy verification, configurable cost defaulting to 12 for both real and dummy timing hashes), rejecting `'!'`/empty hashes and system `public` logins.
  - `create_password_reset` returns the stored canonical `users.email` inside the issuance transaction, and both SMTP delivery and reset URLs use strictly that stored address. Reset delivery runs asynchronously on a bounded task without logging tokens; public auth endpoints enforce bounded sliding-window throttling (`429` before bcrypt).
  - Sessions rotate ID and CSRF token on login, logout, registration, password reset, invite redemption, and password change, and bind to a password-derived authentication fingerprint so any password change immediately invalidates all other active sessions. Session restoration rechecks account existence, MFA enforcement, and email-confirmation policy.
  - Password reset, email confirmation, and invite tokens use `subtle::ConstantTimeEq`, expiry checks, and transactional single-use consumption; setting a password invalidates outstanding invites and password-reset rows in the same transaction.

### T7. CSRF, `_method` spoofing, open redirects, CSP bypass, and form/session DoS (M1)

- **Risk:** Cross-site form posts, `GET` state mutations, unvalidated `intended`/`_return` redirect parameters, missing CSP nonces, oversized form field allocations, or unbounded anonymous session-file creation can hijack user actions or exhaust server resources.
- **Mitigation:**
  - Every state-changing HTTP request (`POST`, `PUT`, `PATCH`, `DELETE`) enforces bounded body and form parsing (4 MiB body cap, field-count/key/value caps) and constant-time `subtle` CSRF token verification **before** applying `_method` form overrides (`PUT`/`PATCH`/`DELETE` on `POST` only). `GET /create-page` is strictly read-only; draft creation and publishing require CSRF-protected `POST`.
  - Cookies set `HttpOnly`, `SameSite=Lax`, mount-scoped `Path`, and `Secure` on HTTPS (`SESSION_SECURE_COOKIE=true`). Flashed `old_input` strips `password`, `password_confirmation`, and `current_password` case-insensitively and enforces byte budgets. Static/status routes bypass session creation; expired sessions are reaped via throttled periodic GC.
  - `url()`, `entity_url()`, `intended`, and `_return` strictly enforce origin and mount confinement (rejecting external origins, `//`, `\`, control chars, and dot segments). Dynamic responses emit per-request CSPRNG CSP nonces (`script-src 'nonce-...' 'strict-dynamic' 'self'`), `X-Content-Type-Options: nosniff`, `X-Frame-Options: SAMEORIGIN`, `Referrer-Policy: same-origin`, and `Cache-Control: private, no-store`.

### T8. Stored XSS and view/asset/icon path traversal (M1)

- **Risk:** Untrusted wiki HTML/Markdown or migrated legacy content can inject scripts; malicious asset, icon, or theme view paths could traverse outside configured directories or follow symlinks.
- **Mitigation:**
  - Non-empty Markdown renders via `comrak` before HTML purification; page HTML, revisions, autosaves, and container `description_html` pass through published `laravel-rust-purifier` on write and display projection (forbidding scripts, event attributes, SVG/MathML, iframes, forms, and `javascript:`/`data:` URIs).
  - `oxshelf-views` uses descriptor-relative `O_NOFOLLOW` confined file opens on Unix for static public assets (`public/dist/` and root images), SVG icons (via `oxblade-icons`), and migrated `.blade.html` templates (for both `compile_all()` and runtime `render()`), with explicit `oxblade` depth, output, iteration, expansion, and work budgets. Non-Unix platforms rely on the documented read-only application-owned deployment tree.
  - Maintain `#![forbid(unsafe_code)]`, `clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`, and `cargo-deny` across all workspace crates.

## 4. Residual risks and non-goals (M1 scope)

- M1 covers core wiki entities, `joint_permissions`, drafts/revisions, standard `$2y$` auth, roles, users, settings, recycle bin, `oxblade` views with `oxblade-icons`, and stock BookStack `public/dist/` assets. M2–M6 will extend this threat model for full editor/upload storage modes (`local_secure_restricted`), attachments, REST API, PDF/ZIP exports (SSRF/decompression bounds), enterprise SSO/MFA (SAML/OIDC/LDAP/legacy `mfa_values`), and OAuth 2.1 MCP authorization, adding dedicated fuzz targets for each new parser boundary.
- Operators remain responsible for TLS termination at the reverse proxy, database transport encryption, strong `APP_KEY` generation, and filesystem permissions on the host.
